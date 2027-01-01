//! Which plugin root an install lands on (ADR-0030).
//!
//! The rule is one place, because three callers need the same answer: the
//! streamed upload (which chooses before the first payload byte), the
//! path install behind `plugin.install`, and the CLI. "The smallest volume
//! that fits" keeps the big volume free for the next, bigger package; an
//! installed plugin never moves, so an upgrade stays where the index says.

use super::*;
use crate::kernel::failure::{RootRoom, SpaceShortfall};

/// 装完之后至少还要留在卷上的可用空间比例。
///
/// 安装树的字节只是安装这一件事：装完日志、journal、临时文件和别的写入还要
/// 落盘。规则是「解压树最多占可用空间的 90%」，所以问磁盘要的空间是
/// `解压树 / (1 − 10%)`。
pub(crate) const KEEP_FREE_PERCENT: u64 = 10;

/// 把「解压树要多少字节」换成「安装前卷上至少要有多少字节」。
///
/// 90% 规则只在这里和 `storage_package_cap` 两处落地：选根、暂存检查、以及
/// 后面的读取式安装共用同一个换算，免得三处各算一遍。
pub(crate) fn with_headroom(unpacked: u64) -> u64 {
    let keep = 100 - KEEP_FREE_PERCENT;
    unpacked.saturating_mul(100).saturating_add(keep - 1) / keep
}

/// One candidate root with what its volume reports. `None` is a volume the
/// platform could not measure (not mounted, permission denied): it may still
/// be usable, it just cannot win the "smallest that fits" comparison.
pub(crate) type Candidate = (PathBuf, Option<u64>);

/// The root an install writes to.
///
/// - A core package goes to `<data>/cores` and nowhere else ([`core_root`]).
/// - An installed plugin stays on its recorded root. Asking for a different
///   one is refused, not silently honored: two copies of one id is the state
///   this whole index exists to avoid.
/// - An explicit root must be one of `plugins_dir`, otherwise it is a typo
///   dressed as a path.
/// - Otherwise the smallest volume that fits wins. Nothing fitting is a
///   refusal that names every root and its free bytes, so the operator can
///   see which volume is short.
///
/// `needed` is the unpacked tree; the check asks for that tree plus the
/// 10% the volume keeps free ([`with_headroom`]).
pub(crate) fn install_root(
    paths: &Paths,
    domain: Domain,
    id: &str,
    requested: Option<&Path>,
    needed: u64,
) -> Result<PathBuf, ProblemError> {
    if domain == Domain::Core {
        return core_root(paths, id, requested, needed);
    }
    // A root that is not configured is a malformed request whatever else is
    // true, so it is checked first: answering "already installed elsewhere"
    // would hide the typo.
    let requested = match requested {
        Some(requested) => Some(configured(paths, requested)?),
        None => None,
    };

    // One lookup for the refusal payload: how much an uninstall would return.
    // It is 0 when nothing is installed, which is the whole answer for a fresh
    // install.
    let installed = installed_version_bytes_at(&crate::kernel::layout::plugin_dir(paths, id));
    let demand = Demand {
        id,
        needed,
        installed,
    };

    if let Some(recorded) = crate::platform::locations::root_of(paths, id) {
        if let Some(requested) = &requested {
            if normalize(requested) != normalize(&recorded) {
                return Err(Problem::Conflict.error(format!(
                    "plugin {} is installed in {}; installing it into {} would leave two copies — uninstall it first",
                    id,
                    recorded.display(),
                    requested.display()
                )));
            }
        }
        // Only the bytes this install writes are asked for: the old copy is
        // still on the volume until the commit, but it is already outside
        // `free`, so counting it again would refuse upgrades that fit (#329).
        // A root that cannot hold `needed` is refused here with numbers
        // instead of failing halfway through a staging tree.
        require_room(&recorded, demand)?;
        return Ok(recorded);
    }

    if let Some(requested) = requested {
        require_room(&requested, demand)?;
        return Ok(requested);
    }

    let candidates = candidates(paths);
    choose_root(&candidates, with_headroom(needed))
        .ok_or_else(|| insufficient(&candidates, demand, None))
}

/// A core package has exactly one home: `<data>/cores` (ADR-0050).
///
/// Host-managed components do not join the "smallest volume that fits" rule and
/// do not accept a plugin root: landing in `plugins/` is exactly the state the
/// domain split exists to prevent, because the scan would then load host code as
/// a user plugin.
fn core_root(
    paths: &Paths,
    id: &str,
    requested: Option<&Path>,
    needed: u64,
) -> Result<PathBuf, ProblemError> {
    if let Some(requested) = requested {
        if normalize(requested) != normalize(&paths.cores_dir) {
            return Err(Problem::Invalid.error(format!(
                "system components install only into {}; {} is not that directory",
                paths.cores_dir.display(),
                requested.display()
            )));
        }
    }
    // The host owns this directory and it may not exist on a fresh install; the
    // room check needs something to measure.
    fs::create_dir_all(&paths.cores_dir).map_err(|error| {
        Problem::Internal.error(format!("create {}: {}", paths.cores_dir.display(), error))
    })?;
    let demand = Demand {
        id,
        needed,
        installed: installed_version_bytes_at(&paths.cores_dir.join(id)),
    };
    require_room(&paths.cores_dir, demand)?;
    Ok(paths.cores_dir.clone())
}

/// 这台机器现在最多能收多大的包：最宽的那个插件根的 90%。
///
/// 上传入口用它做请求时的上限（`max_package_bytes` 只是 operator 的绝对策略
/// 上限）。量不到任何根时返回 `None`，调用方退回策略上限——"量不到"不是
/// "没有空间"。
#[cfg(feature = "http")]
pub(crate) fn storage_package_cap(paths: &Paths) -> Option<u64> {
    candidates(paths)
        .iter()
        .filter_map(|(_, free)| *free)
        .max()
        .map(|free| free.saturating_mul(100 - KEEP_FREE_PERCENT) / 100)
}

/// What one space check asks a volume for: which plugin, how many bytes the new
/// tree needs, and how many bytes an uninstall would give back.
///
/// The three travel together — the check, the refusal sentence and the 507
/// payload all read the same numbers — so they are one value instead of three
/// positional parameters that a caller could pass in the wrong order.
#[derive(Debug, Clone, Copy)]
struct Demand<'a> {
    id: &'a str,
    needed: u64,
    installed: u64,
}

/// `root` needs `needed` bytes of room, or the install is refused with the
/// numbers. A root the platform cannot measure is left to fail on its own
/// write: refusing here would block a root that is simply not readable yet.
fn require_room(root: &Path, demand: Demand<'_>) -> Result<(), ProblemError> {
    require_room_at(root, demand, crate::platform::locations::free_bytes)
}

/// The check with the measurement injected, so the refusal is testable without
/// filling a real volume.
fn require_room_at(
    root: &Path,
    demand: Demand<'_>,
    free: impl Fn(&Path) -> Option<u64>,
) -> Result<(), ProblemError> {
    let Some(free) = free(root) else {
        return Ok(());
    };
    if free < with_headroom(demand.needed) {
        return Err(insufficient(
            &[(root.to_path_buf(), Some(free))],
            demand,
            Some(root),
        ));
    }
    Ok(())
}

/// The configured spelling of `requested`, so the caller's `--root` and the
/// recorded root compare as the same string.
fn configured(paths: &Paths, requested: &Path) -> Result<PathBuf, ProblemError> {
    paths
        .plugin_roots
        .iter()
        .find(|root| normalize(root) == normalize(requested))
        .cloned()
        .ok_or_else(|| {
            Problem::Invalid.error(format!(
                "root {} is not one of plugins_dir ({})",
                requested.display(),
                list(&paths.plugin_roots)
            ))
        })
}

/// Every root with its free bytes, in priority order.
///
/// The default root is created here: it lives under `data_dir`, the host owns
/// it, and a first install needs something to measure. A configured extra root
/// is left alone — if its volume is not mounted, it must stay unmeasurable.
pub(crate) fn candidates(paths: &Paths) -> Vec<Candidate> {
    let _ = fs::create_dir_all(paths.default_plugin_root());
    paths
        .plugin_roots
        .iter()
        .map(|root| (root.clone(), crate::platform::locations::free_bytes(root)))
        .collect()
}

/// The smallest measured volume that can take `needed` bytes. Unmeasured roots
/// never win: they are unknown, not empty, and a wrong guess costs a failed
/// install halfway through the payload.
pub(crate) fn choose_root(candidates: &[Candidate], needed: u64) -> Option<PathBuf> {
    let mut measured: Vec<&Candidate> = candidates
        .iter()
        .filter(|(_, free)| free.is_some())
        .collect();
    measured.sort_by_key(|(_, free)| *free);
    measured
        .into_iter()
        .find(|(_, free)| free.unwrap_or(0) >= needed)
        .map(|(root, _)| root.clone())
}

/// The structured space refusal: its own category (HTTP 507) so a caller can
/// offer "uninstall the old version and retry" instead of showing a server
/// error, and the message carries the numbers.
///
/// The same numbers also go into the payload, because a caller cannot drive a
/// dialog off a sentence: `id` says which plugin to uninstall, `installed`
/// how much that returns, `need` what the check compared against, `root` the
/// root the check ran on (the only volume an uninstall frees), and `roots`
/// what each candidate had free.
fn insufficient(
    candidates: &[Candidate],
    demand: Demand<'_>,
    recorded: Option<&Path>,
) -> ProblemError {
    let mut rows: Vec<String> = Vec::with_capacity(candidates.len());
    let mut roots: Vec<RootRoom> = Vec::with_capacity(candidates.len());
    for (root, free) in candidates {
        let path = root.display().to_string();
        rows.push(match free {
            Some(free) => format!("{} has {} bytes", path, free),
            None => format!("{} is not available", path),
        });
        roots.push(RootRoom {
            root: path,
            free: *free,
        });
    }
    let old = recorded
        .map(|root| {
            format!(
                "; the installed version in {} still takes room",
                root.display()
            )
        })
        .unwrap_or_default();
    Problem::InsufficientSpace
        .error(format!(
            "not enough space to install: need {} bytes ({}% of the volume has to stay free), {}; free space on the volume or uninstall the old version first{}",
            demand.needed,
            KEEP_FREE_PERCENT,
            rows.join(", "),
            old
        ))
        .with_shortfall(SpaceShortfall {
            id: demand.id.to_string(),
            need: demand.needed,
            installed: demand.installed,
            // Which volume an uninstall would free. `null` when the root was
            // not chosen yet: a fresh install has nothing to uninstall.
            root: recorded.map(|root| root.display().to_string()),
            roots,
        })
}

/// A lexical fallback for a root that does not exist yet: canonicalize answers
/// the same path twice only when both exist, and a configured root may not.
fn normalize(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn list(roots: &[PathBuf]) -> String {
    roots
        .iter()
        .map(|root| root.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(root: &str, free: Option<u64>) -> Candidate {
        (PathBuf::from(root), free)
    }

    /// The three numbers a check carries, for the tests that do not care which
    /// plugin they describe.
    fn demand<'a>(id: &'a str, needed: u64, installed: u64) -> Demand<'a> {
        Demand {
            id,
            needed,
            installed,
        }
    }

    /// 90% 规则：装完至少留 10%，所以卷上要放下「解压树 / 0.9」；只够树本身
    /// 的卷仍然会被拒。
    #[test]
    fn a_tenth_of_the_volume_has_to_stay_free() {
        assert_eq!(with_headroom(0), 0);
        assert_eq!(with_headroom(1), 2);
        assert_eq!(with_headroom(100), 112);
        assert_eq!(with_headroom(31_400_000), 34_888_889);

        let temp = crate::platform::test_support::TempDir::new();
        let paths =
            crate::platform::test_support::paths_with_roots(&temp.0, vec![temp.0.join("a")]);
        crate::platform::locations::with_free_bytes(
            |_| Some(111),
            || {
                let error = install_root(&paths, Domain::Plugin, "demo", None, 100)
                    .expect_err("111 bytes cannot keep 10% free after a 100-byte tree");
                assert_eq!(error.problem, Problem::InsufficientSpace);
            },
        );
        crate::platform::locations::with_free_bytes(
            |_| Some(112),
            || {
                assert!(install_root(&paths, Domain::Plugin, "demo", None, 100).is_ok());
            },
        );
    }

    /// The smallest volume that fits wins, so a big volume stays available for
    /// the next, bigger package.
    #[test]
    fn the_smallest_volume_that_fits_wins() {
        let roots = [
            candidate("/data/plugins", Some(20_000_000)),
            candidate("/sd/plugins", Some(200_000_000)),
        ];
        assert_eq!(
            choose_root(&roots, 15_700_000),
            Some(PathBuf::from("/data/plugins"))
        );
        assert_eq!(
            choose_root(&roots, 30_000_000),
            Some(PathBuf::from("/sd/plugins"))
        );
    }

    /// Exactly enough is enough: the comparison is `>=`, and a one-byte
    /// shortfall moves to the next volume.
    #[test]
    fn an_exact_fit_is_a_fit() {
        let roots = [
            candidate("/small", Some(10)),
            candidate("/large", Some(100)),
        ];
        assert_eq!(choose_root(&roots, 10), Some(PathBuf::from("/small")));
        assert_eq!(choose_root(&roots, 11), Some(PathBuf::from("/large")));
    }

    #[test]
    fn nothing_fitting_or_nothing_measured_is_none() {
        let roots = [candidate("/tiny", Some(1)), candidate("/wat", None)];
        assert_eq!(choose_root(&roots, 2), None);
        assert_eq!(choose_root(&[], 0), None);
    }

    /// An unmeasured root is unknown, not empty: it must not win over a
    /// measured root that does fit.
    #[test]
    fn an_unmeasured_root_never_wins() {
        let roots = [candidate("/wat", None), candidate("/ok", Some(5))];
        assert_eq!(choose_root(&roots, 1), Some(PathBuf::from("/ok")));
    }

    /// Ties keep the configured order, so the default root stays the default
    /// when both roots are on the same volume (the usual dev/test case).
    #[test]
    fn a_tie_keeps_the_configured_order() {
        let roots = [
            candidate("/first", Some(100)),
            candidate("/second", Some(100)),
        ];
        assert_eq!(choose_root(&roots, 1), Some(PathBuf::from("/first")));
    }
    #[test]
    fn a_root_outside_the_list_is_a_bad_request() {
        let temp = crate::platform::test_support::TempDir::new();
        let paths =
            crate::platform::test_support::paths_with_roots(&temp.0, vec![temp.0.join("a")]);
        let error = install_root(
            &paths,
            Domain::Plugin,
            "demo",
            Some(Path::new("/elsewhere")),
            1,
        )
        .expect_err("not configured");
        assert!(error.detail().contains("plugins_dir"), "{error}");
        assert!(error.detail().contains("/elsewhere"), "{error}");
    }

    #[test]
    fn an_installed_plugin_keeps_its_recorded_root_and_refuses_another_one() {
        let temp = crate::platform::test_support::TempDir::new();
        let first = temp.0.join("a");
        let second = temp.0.join("b");
        let paths = crate::platform::test_support::paths_with_roots(
            &temp.0,
            vec![first.clone(), second.clone()],
        );
        crate::platform::locations::record(&paths, "demo", &second).expect("record");

        assert_eq!(
            install_root(&paths, Domain::Plugin, "demo", None, 1).expect("recorded"),
            second
        );
        assert_eq!(
            install_root(&paths, Domain::Plugin, "demo", Some(&second), 1).expect("same root"),
            second
        );
        let error =
            install_root(&paths, Domain::Plugin, "demo", Some(&first), 1).expect_err("two copies");
        assert_eq!(error.problem, Problem::Conflict);
        assert!(error.detail().contains("uninstall"), "{error}");
    }

    /// An upgrade stages the new copy while the old one still sits on the
    /// volume, so the check asks for the new tree alone: the installed bytes
    /// are already outside `free` (#329). When they do not fit, the answer is
    /// the structured space refusal, not a half-written staging tree.
    #[test]
    fn a_recorded_root_that_cannot_hold_the_new_tree_is_a_space_refusal() {
        let error = require_room_at(
            Path::new("/data/plugins"),
            demand("demo", 31_400_000, 12_000_000),
            |_| Some(17_500_000),
        )
        .expect_err("the new tree does not fit");
        assert_eq!(error.problem, Problem::InsufficientSpace);
        assert!(error.detail().contains("31400000"), "{error}");
        assert!(error.detail().contains("17500000"), "{error}");
        assert!(error.detail().contains("/data/plugins"), "{error}");

        // The payload is what a dialog runs on: which plugin to uninstall,
        // what the check needed, how much an uninstall would return, and the
        // root it would return it to.
        let shortfall = error.shortfall().expect("the refusal carries numbers");
        assert_eq!(shortfall.id, "demo");
        assert_eq!(shortfall.need, 31_400_000);
        assert_eq!(shortfall.installed, 12_000_000);
        assert_eq!(shortfall.root.as_deref(), Some("/data/plugins"));
        assert_eq!(
            shortfall.roots,
            [RootRoom {
                root: "/data/plugins".into(),
                free: Some(17_500_000),
            }]
        );

        // The installed copy is not room: 20 MB free plus the 12 MB an
        // uninstall would return covers the 31.4 MB tree, but nothing is
        // uninstalled before this check runs.
        let error = require_room_at(
            Path::new("/data/plugins"),
            demand("demo", 31_400_000, 12_000_000),
            |_| Some(20_000_000),
        )
        .expect_err("the old copy is not free space");
        assert_eq!(error.problem, Problem::InsufficientSpace);

        // Enough room (10 bytes plus the 10% the volume keeps free = 12), or an
        // unmeasurable root, is not a refusal.
        assert!(require_room_at(Path::new("/data"), demand("demo", 10, 0), |_| Some(12)).is_ok());
        assert!(require_room_at(Path::new("/data"), demand("demo", 10, 0), |_| Some(11)).is_err());
        assert!(require_room_at(Path::new("/mnt/sd"), demand("demo", 10, 0), |_| None).is_ok());
    }

    #[test]
    fn the_refusal_names_every_root_and_what_it_measured() {
        let error = insufficient(
            &[candidate("/tiny", Some(1)), candidate("/gone", None)],
            demand("demo", 10, 4096),
            Some(Path::new("/tiny")),
        );
        let text = error.detail();
        assert!(text.contains("need 10"), "{text}");
        assert!(text.contains("/tiny has 1 bytes"), "{text}");
        assert!(text.contains("/gone is not available"), "{text}");
        assert!(text.contains("/tiny still takes room"), "{text}");
        assert_eq!(error.problem, Problem::InsufficientSpace);

        // One row per candidate, and an unmeasured root stays null rather than
        // being reported as empty.
        let shortfall = error.shortfall().expect("the refusal carries numbers");
        assert_eq!(shortfall.root.as_deref(), Some("/tiny"));
        assert_eq!(shortfall.need, 10);
        assert_eq!(shortfall.installed, 4096);
        assert_eq!(shortfall.roots[1].root, "/gone");
        assert_eq!(shortfall.roots[1].free, None);

        // A refusal that never picked a root (fresh install into the smallest
        // volume that fits) reports `root: null`: there is nothing to uninstall.
        let picked = insufficient(&[candidate("/tiny", Some(1))], demand("demo", 10, 0), None);
        let shortfall = picked.shortfall().expect("the refusal carries numbers");
        assert_eq!(shortfall.root, None);
    }

    /// A core package never joins the volume comparison: it lands in
    /// `<data>/cores`, whatever the plugin roots are and however roomy they are.
    #[test]
    fn a_core_goes_to_the_cores_directory_and_ignores_the_volume_rule() {
        let temp = crate::platform::test_support::TempDir::new();
        let paths = crate::platform::test_support::paths_with_roots(
            &temp.0,
            vec![temp.0.join("a"), temp.0.join("b")],
        );
        let root = install_root(&paths, Domain::Core, "core-demo", None, 1).expect("core root");
        assert_eq!(root, paths.cores_dir);
        assert!(
            paths.cores_dir.is_dir(),
            "the root is created to be measured"
        );
        assert_eq!(
            install_root(&paths, Domain::Core, "core-demo", Some(&paths.cores_dir), 1)
                .expect("the cores directory as an explicit root"),
            paths.cores_dir
        );
    }

    /// A plugin root spelled as the root of a core install is a refusal, not a
    /// silent redirect: it would put host code where the plugin scan looks.
    #[test]
    fn a_core_refuses_a_plugin_root() {
        let temp = crate::platform::test_support::TempDir::new();
        let plugin_root = temp.0.join("a");
        let paths =
            crate::platform::test_support::paths_with_roots(&temp.0, vec![plugin_root.clone()]);
        let error = install_root(&paths, Domain::Core, "core-demo", Some(&plugin_root), 1)
            .expect_err("a plugin root is not a core root");
        assert_eq!(error.problem, Problem::Invalid);
        assert!(error.detail().contains("cores"), "{error}");
        assert!(error.detail().contains("a"), "{error}");
    }
}
