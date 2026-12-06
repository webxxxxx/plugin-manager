//! 内置 adapter：\`tag=builtin\`，把 svcd 自己的 \`svc\` 服务放进契约。
//!
//! 它不是进程：没有 pid、管道或退出码。\`Ensure\` / \`Quiesce\` 只改变一个进程内的
//! 可用位；\`call\` 直接返回结果。这样 \`svc\` 也能和插件一样被 \`Instance\` 调用，
//! 而不需要一条特殊路径。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};

use crate::kernel::contract::{
    Caller, Contract, Control, EventSink, ImplRef, Invocation, Launcher, Reply, ReplySink, Settled,
    Wire,
};
use crate::kernel::failure::{Failure, Rejection};
use crate::platform::paths::Paths;

use super::builtin_file;
use super::builtin_script;
#[cfg(feature = "flow")]
use super::builtin_url;

/// 内置 adapter 的装配入口：\`tag=builtin\`。
pub struct BuiltinLauncher {
    paths: Option<Arc<Paths>>,
}

impl BuiltinLauncher {
    pub fn new(paths: Option<Arc<Paths>>) -> BuiltinLauncher {
        BuiltinLauncher { paths }
    }
}

impl Launcher for BuiltinLauncher {
    fn launch(&self, contract: &Contract, spec: &ImplRef) -> Result<Box<dyn Wire>, Failure> {
        Ok(Box::new(BuiltinWire::from_ref_with_paths(
            contract,
            spec,
            self.paths.clone(),
        )))
    }
}

/// 进程内的 \`svc\`。\`call\` 的能力面由契约声明；本轮只做最小的版本/健康能力，
/// 具体投影仍由调用方决定。
pub struct BuiltinWire {
    contract: Contract,
    /// Configured roots only; the caller's data directory is added per call.
    roots: Vec<PathBuf>,
    /// `script.run` working directory when the caller has no data directory.
    script_cwd: Option<PathBuf>,
    /// Where per-caller data directories live (`<data>/flows/<id>/data` and
    /// `<data>/plugins/<id>/data`).
    data_dir: Option<PathBuf>,
    /// Blob store root; builtin `url` publishes binary responses here.
    paths: Option<Arc<Paths>>,
    running: Arc<AtomicBool>,
    forced_failure: Option<crate::kernel::failure::Class>,
    /// Test-only: emit this many data events before answering, to prove the
    /// sink reaches a builtin implementation without spawning a process.
    #[cfg(test)]
    emit: Option<usize>,
}

impl BuiltinWire {
    #[cfg(test)]
    pub fn new(contract: Contract) -> BuiltinWire {
        BuiltinWire::with_policy(contract, Vec::new(), None, None, None)
    }

    fn with_policy(
        contract: Contract,
        roots: Vec<PathBuf>,
        script_cwd: Option<PathBuf>,
        data_dir: Option<PathBuf>,
        paths: Option<Arc<Paths>>,
    ) -> BuiltinWire {
        BuiltinWire {
            contract,
            roots,
            script_cwd,
            data_dir,
            paths,
            running: Arc::new(AtomicBool::new(true)),
            forced_failure: None,
            #[cfg(test)]
            emit: None,
        }
    }

    /// The caller's own data directory, if the caller has an identity.
    fn caller_root(&self, caller: Option<&Caller>) -> Option<PathBuf> {
        let data_dir = self.data_dir.as_ref()?;
        let caller = caller?;
        if !crate::kernel::registry::valid_id(caller.id()) {
            return None;
        }
        let id = caller.id();
        Some(match caller {
            Caller::Flow(_) => data_dir.join("flows").join(id).join("data"),
            Caller::Plugin(_) => data_dir.join("plugins").join(id).join("data"),
        })
    }

    /// The roots one call may touch: the caller's data directory first, then
    /// the configured extras (which include `<data>/temp`). An external caller
    /// gets exactly the configured list.
    fn roots_for(&self, caller: Option<&Caller>) -> (Vec<PathBuf>, Option<PathBuf>) {
        let mut roots = self.roots.clone();
        let caller_root = self.caller_root(caller);
        if let Some(root) = &caller_root {
            roots.insert(0, root.clone());
        }
        (roots, caller_root)
    }

    /// The launcher entry: the service spec carries the runtime roots the
    /// supervisor bound at reload.
    #[cfg(test)]
    pub fn from_ref(contract: &Contract, spec: &ImplRef) -> BuiltinWire {
        BuiltinWire::from_ref_with_paths(contract, spec, None)
    }

    pub fn from_ref_with_paths(
        contract: &Contract,
        spec: &ImplRef,
        paths: Option<Arc<Paths>>,
    ) -> BuiltinWire {
        let roots = spec
            .binding
            .get("roots")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(PathBuf::from)
                    .collect()
            })
            .unwrap_or_default();
        let script_cwd = spec
            .binding
            .get("cwd")
            .and_then(Value::as_str)
            .map(PathBuf::from);
        let data_dir = spec
            .binding
            .get("data")
            .and_then(Value::as_str)
            .map(PathBuf::from);
        BuiltinWire::with_policy(contract.clone(), roots, script_cwd, data_dir, paths)
    }

    #[cfg(test)]
    pub fn forced_failure(mut self, class: crate::kernel::failure::Class) -> BuiltinWire {
        self.forced_failure = Some(class);
        self
    }

    #[cfg(test)]
    pub fn emitting(mut self, count: usize) -> BuiltinWire {
        self.emit = Some(count);
        self
    }

    #[allow(clippy::too_many_arguments)]
    /// 会阻塞调用线程的内建能力：url 的非流式方法、file、script。
    /// `svc` 的 version/health/status 只读内存，保持同步即可。
    fn blocks_the_caller(&self) -> bool {
        matches!(self.contract.id.as_str(), "url" | "file" | "script")
    }

    fn value(
        &self,
        caller: Option<&Caller>,
        capability: &str,
        arguments: &Value,
        events: Option<&EventSink>,
        timeout: std::time::Duration,
        cancel: &crate::kernel::contract::CancelToken,
    ) -> Result<Value, Failure> {
        #[cfg(test)]
        if let Some(count) = self.emit {
            if let Some(events) = events {
                for index in 0..count {
                    events(crate::kernel::contract::Event {
                        kind: crate::kernel::contract::EventKind::Data,
                        data: json!({ "n": index }),
                    });
                }
            }
            return Ok(json!({ "emitted": count }));
        }
        let _ = events;
        let (roots, caller_root) = self.roots_for(caller);
        if self.contract.id.as_str() == "file" {
            ensure_caller_root(&caller_root)?;
            return builtin_file::dispatch(&roots, capability, arguments);
        }
        #[cfg(feature = "flow")]
        if self.contract.id.as_str() == "url" {
            return builtin_url::dispatch(
                capability,
                arguments,
                timeout,
                cancel,
                &self.contract.limits,
                events,
                self.paths.as_deref(),
            );
        }
        #[cfg(not(feature = "flow"))]
        if self.contract.id.as_str() == "url" {
            return Err(Failure::new(
                crate::kernel::failure::Class::MissingDependency,
                crate::kernel::failure::Retry::Never,
                "url requires the flow feature; this build has no flow feature",
            ));
        }
        if self.contract.id.as_str() == "script" {
            ensure_caller_root(&caller_root)?;
            let script_cwd = caller_root.as_deref().or(self.script_cwd.as_deref());
            return builtin_script::dispatch(
                &roots,
                script_cwd,
                capability,
                arguments,
                timeout,
                cancel,
                &self.contract.limits,
            );
        }
        match capability {
            "version" => Ok(json!({ "version": env!("CARGO_PKG_VERSION") })),
            "health" => Ok(json!({ "state": "ready" })),
            // The shared conformance fixture contract declares `status`.
            "status" => Ok(json!({ "ok": true })),
            _ => Err(Failure::new(
                crate::kernel::failure::Class::ImplementationError,
                crate::kernel::failure::Retry::Never,
                format!("builtin has no implementation for {capability}"),
            )),
        }
    }
}

/// Create the caller's data directory on first use. Only file/script calls
/// need it; the other builtins never touch the filesystem.
fn ensure_caller_root(root: &Option<PathBuf>) -> Result<(), Failure> {
    let Some(root) = root else {
        return Ok(());
    };
    std::fs::create_dir_all(root).map_err(|error| {
        Failure::new(
            crate::kernel::failure::Class::ImplementationError,
            crate::kernel::failure::Retry::Never,
            format!(
                "cannot create the caller data directory {}: {error}",
                root.display()
            ),
        )
    })
}

impl Wire for BuiltinWire {
    fn call(
        &mut self,
        invocation: Invocation,
        events: Option<EventSink>,
        done: ReplySink,
    ) -> Result<(), Rejection> {
        // The streaming capabilities (#521) take the sink; the sync ones ignore it.
        let _ = events;
        if let Some(class) = self.forced_failure {
            done(Err(Failure::new(
                class,
                class.default_retry(),
                "forced failure",
            )));
            return Ok(());
        }
        if self.contract.capability(&invocation.capability).is_none() {
            done(Err(Failure::new(
                crate::kernel::failure::Class::ImplementationError,
                crate::kernel::failure::Retry::Never,
                format!(
                    "builtin has no capability {}",
                    invocation.capability.as_str()
                ),
            )));
            return Ok(());
        }
        if invocation.cancel.is_cancelled() {
            done(Err(Failure::new(
                crate::kernel::failure::Class::Cancelled,
                crate::kernel::failure::Retry::Never,
                "call was cancelled before dispatch",
            )));
            return Ok(());
        }
        if !self.running.load(Ordering::SeqCst) {
            done(Err(Failure::new(
                crate::kernel::failure::Class::NotRunning,
                crate::kernel::failure::Retry::After(std::time::Duration::from_secs(1)),
                "builtin service is stopped",
            )));
            return Ok(());
        }
        // A stream lives far longer than one engine tick. Keep the daemon loop
        // free (supervision, management drain and flow.cancel all run there) by
        // letting the stream worker own the blocking read loop; the completion
        // callback is the seam that already allows an asynchronous carrier.
        #[cfg(feature = "flow")]
        if self.contract.id.as_str() == "url"
            && matches!(invocation.capability.as_str(), "sse" | "ws")
        {
            let limits = self.contract.limits;
            let paths = self.paths.clone();
            let capability = invocation.capability.as_str().to_string();
            let running = self.running.clone();
            let done = std::sync::Arc::new(std::sync::Mutex::new(Some(done)));
            let worker_done = done.clone();
            let spawned = std::thread::Builder::new()
                .name(format!("url-stream-{capability}"))
                .spawn(move || {
                    let done = worker_done
                        .lock()
                        .expect("stream done slot")
                        .take()
                        .expect("stream done once");
                    let value = if !running.load(Ordering::SeqCst) {
                        Err(Failure::new(
                            crate::kernel::failure::Class::NotRunning,
                            crate::kernel::failure::Retry::After(std::time::Duration::from_secs(1)),
                            "builtin service is stopped",
                        ))
                    } else {
                        builtin_url::dispatch(
                            &capability,
                            &invocation.arguments,
                            invocation.timeout,
                            &invocation.cancel,
                            &limits,
                            events.as_ref(),
                            paths.as_deref(),
                        )
                    };
                    done(value.map(Reply::Value));
                });
            if let Err(error) = spawned {
                if let Some(done) = done.lock().expect("stream done slot").take() {
                    done(Err(Failure::new(
                        crate::kernel::failure::Class::ImplementationError,
                        crate::kernel::failure::Retry::Never,
                        format!("cannot start the stream worker: {error}"),
                    )));
                }
            }
            return Ok(());
        }
        // 同步能力也不能占着事件循环：#549 里一个 62 秒的 url.get 把管理面、
        // 看门狗和 step deadline 一起卡住。与流式分支同一个 seam：call 立刻
        // 返回，结果由 done 交付，晚到的结果由引擎按已 settled 的 step 忽略。
        if self.blocks_the_caller() {
            let worker = BuiltinWire {
                contract: self.contract.clone(),
                roots: self.roots.clone(),
                script_cwd: self.script_cwd.clone(),
                data_dir: self.data_dir.clone(),
                paths: self.paths.clone(),
                running: self.running.clone(),
                forced_failure: self.forced_failure,
                #[cfg(test)]
                emit: self.emit,
            };
            let capability = invocation.capability.as_str().to_string();
            let arguments = invocation.arguments;
            let timeout = invocation.timeout;
            let cancel = invocation.cancel;
            let caller = invocation.caller;
            let done = std::sync::Arc::new(std::sync::Mutex::new(Some(done)));
            let worker_done = done.clone();
            let spawned = std::thread::Builder::new()
                .name(format!("builtin-{capability}"))
                .spawn(move || {
                    let done = worker_done
                        .lock()
                        .expect("builtin done slot")
                        .take()
                        .expect("builtin done once");
                    let value = if !worker.running.load(Ordering::SeqCst) {
                        Err(Failure::new(
                            crate::kernel::failure::Class::NotRunning,
                            crate::kernel::failure::Retry::After(std::time::Duration::from_secs(1)),
                            "builtin service is stopped",
                        ))
                    } else {
                        worker.value(
                            caller.as_ref(),
                            &capability,
                            &arguments,
                            events.as_ref(),
                            timeout,
                            &cancel,
                        )
                    };
                    done(value.map(Reply::Value));
                });
            if let Err(error) = spawned {
                if let Some(done) = done.lock().expect("builtin done slot").take() {
                    done(Err(Failure::new(
                        crate::kernel::failure::Class::ImplementationError,
                        crate::kernel::failure::Retry::Never,
                        format!("cannot start the builtin worker: {error}"),
                    )));
                }
            }
            return Ok(());
        }

        let value = self.value(
            invocation.caller.as_ref(),
            invocation.capability.as_str(),
            &invocation.arguments,
            events.as_ref(),
            invocation.timeout,
            &invocation.cancel,
        );
        done(value.map(Reply::Value));
        Ok(())
    }

    fn lifecycle(&mut self, control: Control) -> Result<Settled, Failure> {
        match control {
            Control::Ensure => {
                self.running.store(true, Ordering::SeqCst);
                Ok(Settled::Ready)
            }
            Control::Quiesce => {
                self.running.store(false, Ordering::SeqCst);
                Ok(Settled::Stopped)
            }
            Control::Probe => Ok(if self.running.load(Ordering::SeqCst) {
                Settled::Ready
            } else {
                Settled::Stopped
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::conformance::{assert_conforming, sample_contract};
    use crate::kernel::contract::{
        Capability, CapabilityName, Control, Effect, EventKind, Instance, Limits, Obligations,
        ServiceId,
    };
    use crate::kernel::failure::Class;
    use crate::kernel::registry::Service;

    fn contract() -> Contract {
        sample_contract(Limits::default())
    }

    fn normal() -> Instance {
        Instance::new(contract(), Box::new(BuiltinWire::new(contract()))).expect("valid contract")
    }

    fn failing(class: Class) -> Instance {
        Instance::new(
            contract(),
            Box::new(BuiltinWire::new(contract()).forced_failure(class)),
        )
        .expect("valid contract")
    }

    #[test]
    fn a_blocking_builtin_call_returns_before_the_call_finishes() {
        // 只 accept、不回包的监听器：url.get 会一直等到自己的 timeout。
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let port = listener.local_addr().expect("addr").port();
        let server = std::thread::spawn(move || {
            let (socket, _) = listener.accept().expect("accept");
            std::thread::sleep(std::time::Duration::from_millis(900));
            drop(socket);
        });

        let service = Service::builtin_url(&crate::platform::limits::test_default());
        let mut instance = Instance::new(
            service.contract.clone(),
            Box::new(BuiltinWire::from_ref(
                &service.contract,
                service.impl_ref.as_ref().expect("spec"),
            )),
        )
        .expect("valid contract");

        let (sender, receiver) = std::sync::mpsc::channel();
        let started = std::time::Instant::now();
        instance
            .call(
                Invocation::new(
                    "get",
                    json!({"url": format!("http://127.0.0.1:{port}/"), "timeout_ms": 500}),
                    std::time::Duration::from_secs(2),
                ),
                None,
                Box::new(move |outcome| {
                    let _ = sender.send(outcome);
                }),
            )
            .expect("accepted");
        let blocked = started.elapsed();
        assert!(
            blocked < std::time::Duration::from_millis(100),
            "call must not block the caller: {blocked:?}"
        );

        let outcome = receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the result arrives later");
        assert!(
            matches!(&outcome, Err(failure) if failure.class == Class::Timeout),
            "a hanging response must time out: {outcome:?}"
        );
        server.join().expect("server");
    }

    #[test]
    fn the_file_builtin_writes_and_reads_through_its_bound_roots() {
        let dir = crate::platform::test_support::TempDir::new();
        let root = dir.0.join("files");
        std::fs::create_dir_all(&root).expect("root");
        let mut service = Service::builtin_file(&crate::platform::limits::test_default());
        if let Some(spec) = service.impl_ref.as_mut() {
            spec.binding = json!({"roots": [root]});
        }
        let mut instance = Instance::new(
            service.contract.clone(),
            Box::new(BuiltinWire::from_ref(
                &service.contract,
                service.impl_ref.as_ref().expect("spec"),
            )),
        )
        .expect("valid contract");

        match instance
            .call_blocking(Invocation::new(
                "write",
                json!({"path": "a.txt", "text": "hi"}),
                std::time::Duration::from_secs(1),
            ))
            .expect("write")
        {
            Reply::Value(value) => assert_eq!(value["bytes"], 2),
        }
        match instance
            .call_blocking(Invocation::new(
                "read",
                json!({"path": "a.txt"}),
                std::time::Duration::from_secs(1),
            ))
            .expect("read")
        {
            Reply::Value(value) => assert_eq!(value["text"], "hi"),
        }
    }

    #[test]
    fn the_url_builtin_publishes_binary_responses_through_the_bound_blob_store() {
        let dir = crate::platform::test_support::TempDir::new();
        let paths = std::sync::Arc::new(Paths::under(&dir.0));
        let body = vec![0x89, b'P', b'N', b'G'];
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let port = listener.local_addr().expect("addr").port();
        let expected = body.clone();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("accept");
            let mut request = [0u8; 8192];
            let _ = std::io::Read::read(&mut socket, &mut request);
            let mut response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                expected.len()
            )
            .into_bytes();
            response.extend_from_slice(&expected);
            std::io::Write::write_all(&mut socket, &response).expect("write");
        });

        let service = Service::builtin_url(&crate::platform::limits::test_default());
        let mut instance = Instance::new(
            service.contract.clone(),
            Box::new(BuiltinWire::from_ref_with_paths(
                &service.contract,
                service.impl_ref.as_ref().expect("spec"),
                Some(paths.clone()),
            )),
        )
        .expect("valid contract");
        let Reply::Value(value) = instance
            .call_blocking(Invocation::new(
                "get",
                json!({"url": format!("http://127.0.0.1:{port}/")}),
                std::time::Duration::from_secs(5),
            ))
            .expect("get");
        server.join().expect("server");
        assert_eq!(value["body"], "");
        let id = value["blob"]["$blob"].as_str().expect("blob id");
        assert_eq!(
            crate::platform::storage::read(&paths, id).expect("stored"),
            body
        );
    }

    #[test]
    fn a_flow_caller_reads_and_writes_its_data_directory() {
        let dir = crate::platform::test_support::TempDir::new();
        let data = dir.0.join("data");
        let mut service = Service::builtin_file(&crate::platform::limits::test_default());
        if let Some(spec) = service.impl_ref.as_mut() {
            spec.binding = json!({"roots": [], "data": data});
        }
        let mut instance = Instance::new(
            service.contract.clone(),
            Box::new(BuiltinWire::from_ref(
                &service.contract,
                service.impl_ref.as_ref().expect("spec"),
            )),
        )
        .expect("valid contract");
        let caller = Caller::Flow("demo".into());
        match instance
            .call_blocking(
                Invocation::new(
                    "write",
                    json!({"path": "a.txt", "text": "hi"}),
                    std::time::Duration::from_secs(1),
                )
                .with_caller(caller.clone()),
            )
            .expect("write")
        {
            Reply::Value(value) => assert_eq!(value["bytes"], 2),
        }
        let written = data.join("flows").join("demo").join("data").join("a.txt");
        assert_eq!(std::fs::read_to_string(&written).expect("written"), "hi");
        match instance
            .call_blocking(
                Invocation::new(
                    "read",
                    json!({"path": "a.txt"}),
                    std::time::Duration::from_secs(1),
                )
                .with_caller(caller),
            )
            .expect("read")
        {
            Reply::Value(value) => assert_eq!(value["text"], "hi"),
        }
    }

    #[test]
    fn a_plugin_caller_uses_the_plugin_data_directory() {
        let dir = crate::platform::test_support::TempDir::new();
        let data = dir.0.join("data");
        let mut service = Service::builtin_file(&crate::platform::limits::test_default());
        if let Some(spec) = service.impl_ref.as_mut() {
            spec.binding = json!({"roots": [], "data": data});
        }
        let mut instance = Instance::new(
            service.contract.clone(),
            Box::new(BuiltinWire::from_ref(
                &service.contract,
                service.impl_ref.as_ref().expect("spec"),
            )),
        )
        .expect("valid contract");
        match instance
            .call_blocking(
                Invocation::new(
                    "write",
                    json!({"path": "a.txt", "text": "hi"}),
                    std::time::Duration::from_secs(1),
                )
                .with_caller(Caller::Plugin("demo".into())),
            )
            .expect("write")
        {
            Reply::Value(value) => assert_eq!(value["bytes"], 2),
        }
        let written = data.join("plugins").join("demo").join("data").join("a.txt");
        assert_eq!(std::fs::read_to_string(&written).expect("written"), "hi");
    }

    #[test]
    fn an_external_caller_uses_only_the_configured_roots() {
        let dir = crate::platform::test_support::TempDir::new();
        let extra = dir.0.join("extra");
        std::fs::create_dir_all(&extra).expect("extra");
        std::fs::write(extra.join("a.txt"), "from extra").expect("file");
        let mut service = Service::builtin_file(&crate::platform::limits::test_default());
        if let Some(spec) = service.impl_ref.as_mut() {
            spec.binding = json!({"roots": [extra], "data": dir.0.join("data")});
        }
        let mut instance = Instance::new(
            service.contract.clone(),
            Box::new(BuiltinWire::from_ref(
                &service.contract,
                service.impl_ref.as_ref().expect("spec"),
            )),
        )
        .expect("valid contract");
        match instance
            .call_blocking(Invocation::new(
                "read",
                json!({"path": "a.txt"}),
                std::time::Duration::from_secs(1),
            ))
            .expect("read")
        {
            Reply::Value(value) => assert_eq!(value["text"], "from extra"),
        }

        let mut bare = Service::builtin_file(&crate::platform::limits::test_default());
        if let Some(spec) = bare.impl_ref.as_mut() {
            spec.binding = json!({"roots": [], "data": dir.0.join("data")});
        }
        let mut instance = Instance::new(
            bare.contract.clone(),
            Box::new(BuiltinWire::from_ref(
                &bare.contract,
                bare.impl_ref.as_ref().expect("spec"),
            )),
        )
        .expect("valid contract");
        let failure = match instance
            .call_blocking(Invocation::new(
                "read",
                json!({"path": "a.txt"}),
                std::time::Duration::from_secs(1),
            ))
            .expect_err("external caller with no roots")
        {
            crate::kernel::failure::CallError::Failed(failure) => failure,
            other => panic!("unexpected call error: {other:?}"),
        };
        assert_eq!(
            failure.class,
            crate::kernel::failure::Class::MissingDependency
        );
    }

    #[cfg(unix)]
    fn shell() -> (std::path::PathBuf, Vec<String>) {
        (
            std::path::PathBuf::from("/bin/sh"),
            vec!["-c".to_string(), "exit 0".to_string()],
        )
    }

    #[cfg(windows)]
    fn shell() -> (std::path::PathBuf, Vec<String>) {
        let program = std::env::var_os("COMSPEC")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("C:\\Windows\\System32\\cmd.exe"));
        (program, vec!["/c".to_string(), "exit 0".to_string()])
    }

    #[test]
    fn a_script_flow_caller_runs_a_program_from_its_data_directory() {
        let (source, args) = shell();
        let dir = crate::platform::test_support::TempDir::new();
        let data = dir.0.join("data");
        let caller_root = data.join("flows").join("demo").join("data");
        std::fs::create_dir_all(&caller_root).expect("caller root");
        let name = source.file_name().expect("shell file name").to_os_string();
        let program = caller_root.join(name);
        std::fs::copy(&source, &program).expect("copy shell");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(&program).expect("metadata").permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&program, permissions).expect("chmod");
        }
        let mut service = Service::builtin_script(&crate::platform::limits::test_default());
        if let Some(spec) = service.impl_ref.as_mut() {
            spec.binding = json!({
                "roots": [],
                "data": data,
                "cwd": dir.0.join("data").join("temp"),
            });
        }
        let mut instance = Instance::new(
            service.contract.clone(),
            Box::new(BuiltinWire::from_ref(
                &service.contract,
                service.impl_ref.as_ref().expect("spec"),
            )),
        )
        .expect("valid contract");
        match instance
            .call_blocking(
                Invocation::new(
                    "run",
                    json!({"program": program, "args": args}),
                    std::time::Duration::from_secs(20),
                )
                .with_caller(Caller::Flow("demo".into())),
            )
            .expect("run")
        {
            Reply::Value(value) => assert_eq!(value["code"], 0, "{value}"),
        }
    }

    #[cfg(not(feature = "flow"))]
    #[test]
    fn url_reports_the_missing_flow_feature() {
        let service = Service::builtin_url(&crate::platform::limits::test_default());
        let mut instance = Instance::new(
            service.contract.clone(),
            Box::new(BuiltinWire::from_ref(
                &service.contract,
                service.impl_ref.as_ref().expect("spec"),
            )),
        )
        .expect("valid contract");
        let failure = match instance
            .call_blocking(Invocation::new(
                "get",
                json!({"url": "https://example.com"}),
                std::time::Duration::from_secs(1),
            ))
            .expect_err("url needs the flow feature")
        {
            crate::kernel::failure::CallError::Failed(failure) => failure,
            other => panic!("unexpected call error: {other:?}"),
        };
        assert_eq!(
            failure.class,
            crate::kernel::failure::Class::MissingDependency
        );
        assert!(
            failure.detail.contains("flow feature"),
            "{}",
            failure.detail
        );
    }

    #[test]
    fn a_caller_data_directory_that_cannot_be_created_fails_the_call() {
        let dir = crate::platform::test_support::TempDir::new();
        let data = dir.0.join("data");
        std::fs::create_dir_all(&data).expect("data");
        std::fs::write(data.join("flows"), "not a directory").expect("blocker");
        let mut service = Service::builtin_file(&crate::platform::limits::test_default());
        if let Some(spec) = service.impl_ref.as_mut() {
            spec.binding = json!({"roots": [], "data": data});
        }
        let mut instance = Instance::new(
            service.contract.clone(),
            Box::new(BuiltinWire::from_ref(
                &service.contract,
                service.impl_ref.as_ref().expect("spec"),
            )),
        )
        .expect("valid contract");
        let failure = match instance
            .call_blocking(
                Invocation::new(
                    "write",
                    json!({"path": "a.txt", "text": "hi"}),
                    std::time::Duration::from_secs(1),
                )
                .with_caller(Caller::Flow("demo".into())),
            )
            .expect_err("the caller data directory cannot be created")
        {
            crate::kernel::failure::CallError::Failed(failure) => failure,
            other => panic!("unexpected call error: {other:?}"),
        };
        assert_eq!(
            failure.class,
            crate::kernel::failure::Class::ImplementationError
        );
        assert!(
            failure.detail.contains("caller data directory"),
            "{}",
            failure.detail
        );
    }

    #[test]
    fn the_builtin_adapter_conforms() {
        assert_conforming(&contract(), normal, failing);
    }

    #[test]
    fn a_builtin_emits_events_through_the_sink_and_answers_with_one_value() {
        let contract = contract();
        let mut instance = Instance::new(
            contract.clone(),
            Box::new(BuiltinWire::new(contract).emitting(3)),
        )
        .expect("valid contract");
        let (tx, rx) = std::sync::mpsc::channel();
        let events: crate::kernel::contract::EventSink = Box::new(move |event| {
            let _ = tx.send(event);
        });
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        instance
            .call(
                Invocation::new("status", json!({}), std::time::Duration::from_secs(1)),
                Some(events),
                Box::new(move |outcome| {
                    let _ = done_tx.send(outcome);
                }),
            )
            .expect("dispatch");

        let mut seen = Vec::new();
        while let Ok(event) = rx.try_recv() {
            seen.push(event);
        }
        assert_eq!(seen.len(), 3);
        assert!(seen.iter().all(|event| event.kind == EventKind::Data));
        assert_eq!(seen[2].data, json!({"n": 2}));
        match done_rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .expect("done")
        {
            Ok(Reply::Value(value)) => assert_eq!(value["emitted"], 3),
            other => panic!("unexpected outcome: {other:?}"),
        }
    }

    #[test]
    fn the_url_service_declares_its_stream_capabilities() {
        let service = Service::builtin_url(&crate::platform::limits::test_default());
        let sse = service
            .contract
            .capability(&CapabilityName::new("sse"))
            .expect("sse");
        assert!(sse.stream);
        assert_eq!(sse.effect, Effect::Read);
        assert!(sse.idempotent);
        let ws = service
            .contract
            .capability(&CapabilityName::new("ws"))
            .expect("ws");
        assert!(ws.stream);
        assert_eq!(ws.effect, Effect::Write);
        assert!(!ws.idempotent);
        let get = service
            .contract
            .capability(&CapabilityName::new("get"))
            .expect("get");
        assert!(!get.stream);
    }

    #[test]
    fn the_svc_tag_is_registered_at_the_test_assembly_point() {
        let mut launchers = crate::kernel::contract::Launchers::default();
        launchers.register("builtin", Box::new(BuiltinLauncher::new(None)));
        match launchers.launch(
            contract(),
            &ImplRef {
                tag: "builtin".into(),
                binding: json!({ "service": "svc" }),
            },
        ) {
            Ok(_) => {}
            Err(error) => panic!("the builtin tag must launch: {error:?}"),
        }
    }

    #[test]
    fn the_builtin_reports_version_and_health_by_capability_name() {
        let capability = |name: &str| Capability {
            name: CapabilityName::new(name),
            stream: false,
            desc: String::new(),
            input_schema: None,
            output_schema: None,
            effect: Effect::Read,
            idempotent: true,
        };
        let contract = Contract::new(
            ServiceId::new("svc"),
            "1.0.0",
            vec![capability("version"), capability("health")],
            Obligations::default(),
            Class::ALL.to_vec(),
            Limits::default(),
        );
        let mut instance = Instance::new(contract.clone(), Box::new(BuiltinWire::new(contract)))
            .expect("valid contract");

        match instance
            .call_blocking(Invocation::new(
                "version",
                json!({}),
                std::time::Duration::from_secs(1),
            ))
            .expect("version call")
        {
            Reply::Value(value) => assert_eq!(value["version"], env!("CARGO_PKG_VERSION")),
        }
        match instance
            .call_blocking(Invocation::new(
                "health",
                json!({}),
                std::time::Duration::from_secs(1),
            ))
            .expect("health call")
        {
            Reply::Value(value) => assert_eq!(value["state"], "ready"),
        }
    }

    #[test]
    fn a_declared_but_unimplemented_capability_is_an_implementation_error() {
        let capability = Capability {
            name: CapabilityName::new("missing"),
            stream: false,
            desc: String::new(),
            input_schema: None,
            output_schema: None,
            effect: Effect::Read,
            idempotent: true,
        };
        let contract = Contract::new(
            ServiceId::new("svc"),
            "1.0.0",
            vec![capability],
            Obligations::default(),
            Class::ALL.to_vec(),
            Limits::default(),
        );
        let mut instance = Instance::new(contract.clone(), Box::new(BuiltinWire::new(contract)))
            .expect("valid contract");
        match instance.call_blocking(Invocation::new(
            "missing",
            json!({}),
            std::time::Duration::from_secs(1),
        )) {
            Err(crate::kernel::failure::CallError::Failed(failure)) => {
                assert_eq!(failure.class, Class::ImplementationError)
            }
            other => panic!("expected a classified failure, got {other:?}"),
        }
    }

    #[test]
    fn the_builtin_reports_version_and_stops() {
        let mut instance = normal();
        let version = instance
            .call_blocking(Invocation::new(
                "status",
                json!({}),
                std::time::Duration::from_secs(1),
            ))
            .expect("call");
        match version {
            Reply::Value(value) => assert_eq!(value["ok"], true),
        }

        assert_eq!(instance.lifecycle(Control::Quiesce), Ok(Settled::Stopped));
        assert_eq!(instance.lifecycle(Control::Probe), Ok(Settled::Stopped));
    }

    /// End-to-end through the real `BuiltinWire`: the carrier's sink reaches a
    /// step record, and the result is still one value (#523).
    #[cfg(feature = "flow")]
    #[test]
    fn builtin_events_reach_a_run_record() {
        use crate::orchestrate::ops::calls::{CallError, StepCalls, TargetFacts};
        use crate::orchestrate::ops::engine::Engine;
        use crate::platform::clock::{Clock, Now};
        use crate::platform::config::Config;
        use crate::platform::paths::Paths;
        use crate::platform::settings::Settings;
        use crate::platform::test_support::TempDir;

        struct Calls {
            contract: Contract,
            instance: Instance,
        }

        impl StepCalls for Calls {
            fn target(&self, _service: &str, capability: &str) -> Option<TargetFacts> {
                let capability = self.contract.capability(&CapabilityName::new(capability))?;
                Some(TargetFacts {
                    effect: capability.effect,
                    idempotent: capability.idempotent,
                    default_timeout: std::time::Duration::from_secs(30),
                })
            }

            fn binding(&self, _service: &str) -> Option<Value> {
                Some(json!({}))
            }

            #[allow(clippy::too_many_arguments)]
            fn invoke(
                &mut self,
                _flow: &str,
                _service: &str,
                capability: &str,
                arguments: Value,
                timeout: std::time::Duration,
                events: Option<crate::kernel::contract::EventSink>,
                _parent: Option<crate::kernel::contract::ParentRef>,
                done: ReplySink,
            ) -> Result<crate::kernel::contract::CancelToken, CallError> {
                let invocation = Invocation::new(capability, arguments, timeout);
                let token = invocation.cancel.clone();
                self.instance
                    .call(invocation, events, done)
                    .map_err(CallError::Rejected)?;
                Ok(token)
            }
        }

        let dir = TempDir::new();
        let config = Config::with_paths(Settings::default(), None, Paths::under(&dir.0));
        let boot = 1_700_000_000_000u64;
        let mut engine = Engine::new(&config, boot);
        let clock = Clock::fixed(boot);
        let now = Now::at(0, boot / 1000);

        let contract = contract();
        let instance = Instance::new(
            contract.clone(),
            Box::new(BuiltinWire::new(contract.clone()).emitting(3)),
        )
        .expect("valid contract");
        let mut calls = Calls { contract, instance };

        let flow = json!({
            "steps": [{"id": "run", "target": "events.status"}],
            "capability": {"name": "run", "desc": "d", "output": "run",
                           "effect": "read", "idempotent": true}
        });
        let flow =
            crate::orchestrate::check::parse(&flow, &crate::platform::limits::test_default())
                .expect("valid flow");
        let id = engine
            .submit(
                "events".into(),
                flow,
                json!({}),
                Value::Null,
                crate::orchestrate::model::run::Trigger::Manual {
                    source: "test".into(),
                },
                None,
                &clock,
            )
            .expect("admitted");
        engine.tick(now, &clock, &mut calls);
        engine.tick(now, &clock, &mut calls);

        let record = engine.get(&id).expect("record");
        assert_eq!(
            record.state,
            crate::orchestrate::model::run::RunState::Succeeded
        );
        let step = &record.steps[0];
        assert_eq!(step.events.len(), 3);
        assert_eq!(step.events[0].kind, "data");
        assert_eq!(step.events[0].seq, 0);
        assert_eq!(
            step.output_preview.as_deref(),
            Some("{\"emitted\":3}"),
            "the carrier still answers with one value"
        );
    }
}
