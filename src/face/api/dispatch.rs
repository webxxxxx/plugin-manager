//! Handler and console-asset lookup, plus the `Face` implementation for
//! `ApiFace`, split out of `api.rs` so that file stays inside its size budget.
//! Most route tables sit next to the macro that builds them; the orchestration
//! rows keep theirs beside their handlers.

use super::*;

pub(super) fn handler_for(name: &str) -> Option<HandlerKind> {
    API_CLAIM_HANDLERS
        .iter()
        .chain(API_JSON_HANDLERS)
        .chain(API_QUIET_HANDLERS)
        .chain(orchestrate::HANDLERS)
        .find(|(candidate, _)| *candidate == name)
        .map(|(_, handler)| *handler)
}

/// The console page and its tab icon share one embedded-asset table.
pub(super) fn console_response(request: &Request) -> Response {
    match console::find(request.path_only()) {
        Some(asset) => console::response(asset, http::header(&request.headers, "if-none-match")),
        None => error_response(404, "not_found", "console asset not found"),
    }
}

impl Face for ApiFace {
    fn route(&self, method: &str, path: &str) -> Option<Route> {
        match routes::resolve(method, path) {
            routes::Match::Found(matched) if matched.spec.owner == routes::Owner::Api => {
                Some(matched.spec.route(&self.config.limits))
            }
            routes::Match::MethodNotAllowed { owners, spec, .. } if owners.api_claims() => {
                Some(spec.route_for_405())
            }
            _ => None,
        }
    }

    fn handle(&self, request: Request, done: Completion) {
        let matched = match routes::resolve(&request.method, &request.path) {
            routes::Match::Found(matched) => matched,
            routes::Match::MethodNotAllowed { allow, .. } => {
                done.complete(Exchange::Response(method_not_allowed(&allow)));
                return;
            }
            routes::Match::NotFound => {
                done.complete(Exchange::Response(error_response(
                    500,
                    "internal",
                    "face handled a route it did not claim",
                )));
                return;
            }
        };
        match matched.spec.endpoint {
            Endpoint::ExportSpk | Endpoint::ExportBundle => {
                let Some(target) = export::export_target(&request.method, &request.path) else {
                    done.complete(Exchange::Response(error_response(
                        500,
                        "internal",
                        "export route mismatch",
                    )));
                    return;
                };
                done.complete(Exchange::Stream(Box::new(export::ExportStream::open(
                    target,
                    self.config.paths.clone(),
                    self.config.settings.allow_insecure_install,
                ))));
            }
            Endpoint::BlobDownload | Endpoint::FileDownload => {
                let Some(target) = blob::download_target(&request.method, &request.path) else {
                    done.complete(Exchange::Response(error_response(
                        500,
                        "internal",
                        "download route mismatch",
                    )));
                    return;
                };
                done.complete(Exchange::Stream(Box::new(blob::DownloadStream::open(
                    &request,
                    target,
                    self.config.paths.clone(),
                ))));
            }
            Endpoint::ConsoleWs => {
                done.complete(self.console_ws(&request));
            }
            Endpoint::ConsoleFlowEvents => {
                done.complete(self.flow_events());
            }
            Endpoint::RunEvents => {
                done.complete(self.run_events(&request, &matched));
            }
            Endpoint::Login => {
                done.complete(Exchange::Response(self.login(&request)));
            }
            Endpoint::Logout => {
                done.complete(Exchange::Response(self.logout(&request)));
            }
            Endpoint::Console | Endpoint::ConsoleAsset => {
                done.complete(Exchange::Response(console_response(&request)));
            }
            Endpoint::UnknownApi => {
                done.complete(Exchange::Response(error_response(
                    404,
                    "not_found",
                    "unknown endpoint",
                )));
            }
            Endpoint::Api(name) => {
                if request.principal == AuthKind::Cookie
                    && http::is_write_method(&request.method)
                    && !http::csrf_ok(&request.headers)
                {
                    done.complete(Exchange::Response(error_response(
                        403,
                        "forbidden",
                        "cookie writes require Origin and X-Svcd-Csrf",
                    )));
                    return;
                }
                let Some(handler) = handler_for(name) else {
                    done.complete(Exchange::Response(error_response(
                        500,
                        "internal",
                        "no handler for route",
                    )));
                    return;
                };
                let call = ApiCall::new(&request, &matched);
                match handler {
                    HandlerKind::Response(handle) => {
                        done.complete(Exchange::Response(handle(self, &call)));
                    }
                }
            }
            _ => {
                done.complete(Exchange::Response(error_response(
                    500,
                    "internal",
                    "face handled a route it did not claim",
                )));
            }
        }
    }
}
