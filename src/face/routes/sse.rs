//! 协议型流式路由（P4）：控制台 WebSocket、编排页快照 SSE 与一条 run 的
//! 事件流。这些行不能走 API 宏表——它们要 `Body::Streamed` 与 `Run::Inline`，
//! 单独放在这里也让 `routes.rs` 的行数预算只装通用规则。

use super::*;

pub(super) static SPECS: &[RouteSpec] = &[
    row(
        Endpoint::ConsoleWs,
        Owner::Api,
        GET,
        Pattern::Exact(&["/api/v1/ws"]),
        Body::Streamed,
        Run::Inline,
        false,
        0,
    ),
    row(
        Endpoint::ConsoleFlowEvents,
        Owner::Api,
        GET,
        Pattern::Exact(&["/api/v1/flows/events"]),
        Body::Streamed,
        Run::Inline,
        false,
        0,
    ),
    row(
        Endpoint::RunEvents,
        Owner::Api,
        GET,
        Pattern::Segments(&[
            lit("api"),
            lit("v1"),
            lit("runs"),
            param("id"),
            lit("events"),
        ]),
        Body::Streamed,
        Run::Inline,
        false,
        0,
    ),
];
