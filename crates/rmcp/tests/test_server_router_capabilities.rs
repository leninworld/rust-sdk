#![cfg(all(feature = "client", feature = "server", not(feature = "local")))]

use std::{borrow::Cow, sync::Arc};

use rmcp::{
    ServerHandler, ServiceExt,
    handler::server::router::{Router, prompt::PromptRoute, tool::ToolRoute},
    model::{
        CallToolResponse, CallToolResult, ClientJsonRpcMessage, CreateTaskResult, ErrorCode,
        GetPromptResult, Prompt, ProtocolVersion, ServerCapabilities, ServerConfig,
        ServerJsonRpcMessage, ServerResult, Task, TaskStatus, Tool,
    },
    transport::{IntoTransport, Transport},
};

struct DefaultHandler;

impl ServerHandler for DefaultHandler {}

const MODERN_ONLY_VERSIONS: &[ProtocolVersion] = &[ProtocolVersion::V_2026_07_28];

struct ModernOnlyHandler;

impl ServerHandler for ModernOnlyHandler {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tasks()
                .build(),
        )
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(MODERN_ONLY_VERSIONS)
    }
}

struct ToolsOnlyHandler;

impl ServerHandler for ToolsOnlyHandler {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }
}

struct FalseListChangedHandler;

impl ServerHandler for FalseListChangedHandler {
    fn get_info(&self) -> ServerConfig {
        let mut capabilities = ServerCapabilities::builder().enable_tools().build();
        capabilities.tools.as_mut().unwrap().list_changed = Some(false);
        ServerConfig::new(capabilities)
    }
}

struct PreservingHandler;

impl ServerHandler for PreservingHandler {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_prompts()
                .enable_prompts_list_changed()
                .enable_resources()
                .enable_resources_list_changed()
                .enable_tools()
                .enable_tool_list_changed()
                .build(),
        )
    }
}

fn router<S: ServerHandler>(handler: S, with_prompt: bool) -> Router<S> {
    let router = Router::new(handler).with_tool(ToolRoute::new_dyn(
        Tool::new("test-tool", "test", Arc::new(Default::default())),
        |_context| {
            Box::pin(async { Ok(CallToolResult::structured(serde_json::json!(["test"])).into()) })
        },
    ));

    if with_prompt {
        router.with_prompt(PromptRoute::new_dyn(
            Prompt::new("test-prompt", Some("test"), None),
            |_context| Box::pin(async { Ok(GetPromptResult::default().into()) }),
        ))
    } else {
        router
    }
}

fn message(raw: &str) -> ClientJsonRpcMessage {
    serde_json::from_str(raw).unwrap()
}

async fn result_value(client: &mut impl Transport<rmcp::RoleClient>) -> serde_json::Value {
    match client.receive().await.unwrap() {
        ServerJsonRpcMessage::Response(response) => serde_json::to_value(response.result).unwrap(),
        response => panic!("expected response, got {response:?}"),
    }
}

async fn error_value(client: &mut impl Transport<rmcp::RoleClient>) -> rmcp::ErrorData {
    match client.receive().await.unwrap() {
        ServerJsonRpcMessage::Error(error) => error.error,
        response => panic!("expected error, got {response:?}"),
    }
}

fn complete_meta(version: &str, tasks: bool) -> serde_json::Value {
    let capabilities = if tasks {
        serde_json::json!({"extensions": {"io.modelcontextprotocol/tasks": {}}})
    } else {
        serde_json::json!({})
    };
    serde_json::json!({
        "io.modelcontextprotocol/protocolVersion": version,
        "io.modelcontextprotocol/clientInfo": {
            "name": "test-client",
            "version": "0.0.1"
        },
        "io.modelcontextprotocol/clientCapabilities": capabilities
    })
}

fn request(id: u64, method: &str, mut params: serde_json::Value) -> ClientJsonRpcMessage {
    let object = params.as_object_mut().expect("params must be an object");
    serde_json::from_value(serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": object,
    }))
    .unwrap()
}

fn task_router() -> Router<ModernOnlyHandler> {
    Router::new(ModernOnlyHandler).with_tool(ToolRoute::new_dyn(
        Tool::new("task-tool", "test", Arc::new(Default::default())),
        |_context| {
            Box::pin(async {
                Ok(CallToolResponse::Task(CreateTaskResult::new(Task::new(
                    "task-1",
                    TaskStatus::Working,
                    "2026-11-29T00:00:00Z",
                    "2026-11-29T00:00:00Z",
                ))))
            })
        },
    ))
}

async fn response_capabilities<S: ServerHandler>(
    router: Router<S>,
) -> (ServerCapabilities, ServerCapabilities) {
    let (server_transport, client_transport) = tokio::io::duplex(4096);
    let server = tokio::spawn(async move { router.serve(server_transport).await });
    let mut client = IntoTransport::<rmcp::RoleClient, _, _>::into_transport(client_transport);

    client
        .send(message(
            r#"{
                "jsonrpc": "2.0",
                "id": 1,
                "method": "server/discover",
                "params": {
                    "_meta": {
                        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                        "io.modelcontextprotocol/clientInfo": {
                            "name": "test-client",
                            "version": "0.0.1"
                        },
                        "io.modelcontextprotocol/clientCapabilities": {}
                    }
                }
            }"#,
        ))
        .await
        .unwrap();
    let discover_capabilities = match client.receive().await.unwrap() {
        ServerJsonRpcMessage::Response(response) => match response.result {
            ServerResult::DiscoverResult(result) => result.capabilities,
            result => panic!("expected discover result, got {result:?}"),
        },
        response => panic!("expected discover response, got {response:?}"),
    };

    client
        .send(message(
            r#"{
                "jsonrpc": "2.0",
                "id": 2,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-11-25",
                    "capabilities": {},
                    "clientInfo": { "name": "test-client", "version": "0.0.1" }
                }
            }"#,
        ))
        .await
        .unwrap();
    let initialize_capabilities = match client.receive().await.unwrap() {
        ServerJsonRpcMessage::Response(response) => match response.result {
            ServerResult::InitializeResult(result) => result.capabilities,
            result => panic!("expected initialize result, got {result:?}"),
        },
        response => panic!("expected initialize response, got {response:?}"),
    };

    server.await.unwrap().unwrap().cancel().await.unwrap();
    (initialize_capabilities, discover_capabilities)
}

fn assert_router_tools(capabilities: &ServerCapabilities, list_changed: Option<bool>) {
    assert_eq!(
        capabilities.tools.as_ref().unwrap().list_changed,
        list_changed
    );
}

#[tokio::test]
async fn router_capabilities_are_advertised_on_both_lifecycle_paths() {
    let (initialize, discover) = response_capabilities(router(DefaultHandler, true)).await;
    assert_router_tools(&initialize, Some(true));
    assert_router_tools(&discover, None);
    assert!(initialize.prompts.is_some());
    assert!(discover.prompts.is_some());

    let (initialize, discover) = response_capabilities(router(DefaultHandler, false)).await;
    assert_router_tools(&initialize, Some(true));
    assert_router_tools(&discover, None);
    assert!(initialize.prompts.is_none());
    assert!(discover.prompts.is_none());

    for with_prompt in [true, false] {
        let (initialize, discover) =
            response_capabilities(router(ToolsOnlyHandler, with_prompt)).await;
        assert_router_tools(&initialize, Some(true));
        assert_router_tools(&discover, None);
        assert_eq!(initialize.prompts.is_some(), with_prompt);
        assert_eq!(discover.prompts.is_some(), with_prompt);
    }

    let (initialize, discover) =
        response_capabilities(router(FalseListChangedHandler, false)).await;
    assert_router_tools(&initialize, Some(true));
    assert_router_tools(&discover, Some(false));

    let (initialize, discover) = response_capabilities(router(PreservingHandler, true)).await;
    for capabilities in [&initialize, &discover] {
        assert_router_tools(capabilities, Some(true));
        assert_eq!(
            capabilities.prompts.as_ref().unwrap().list_changed,
            Some(true)
        );
        assert_eq!(
            capabilities.resources.as_ref().unwrap().list_changed,
            Some(true)
        );
    }
}

#[tokio::test]
async fn router_lists_use_modern_cache_hints() {
    let (server_transport, client_transport) = tokio::io::duplex(4096);
    let server =
        tokio::spawn(async move { router(DefaultHandler, true).serve(server_transport).await });
    let mut client = IntoTransport::<rmcp::RoleClient, _, _>::into_transport(client_transport);
    let meta = r#""_meta": {
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": "test-client", "version": "0.0.1"},
        "io.modelcontextprotocol/clientCapabilities": {}
    }"#;

    for (id, method) in [(1, "tools/list"), (2, "prompts/list")] {
        client
            .send(message(&format!(
                r#"{{"jsonrpc":"2.0","id":{id},"method":"{method}","params":{{{meta}}}}}"#
            )))
            .await
            .unwrap();
        let result = result_value(&mut client).await;
        assert_eq!(result["ttlMs"], 0);
        assert_eq!(result["cacheScope"], "private");
    }

    server.await.unwrap().unwrap().cancel().await.unwrap();
}

#[tokio::test]
async fn router_tools_list_keeps_legacy_wire_shape() {
    let (server_transport, client_transport) = tokio::io::duplex(4096);
    let server =
        tokio::spawn(async move { router(DefaultHandler, false).serve(server_transport).await });
    let mut client = IntoTransport::<rmcp::RoleClient, _, _>::into_transport(client_transport);

    client
        .send(message(
            r#"{
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-11-25",
                    "capabilities": {},
                    "clientInfo": {"name": "test-client", "version": "0.0.1"}
                }
            }"#,
        ))
        .await
        .unwrap();
    result_value(&mut client).await;

    client
        .send(message(
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        ))
        .await
        .unwrap();
    let result = result_value(&mut client).await;
    for field in ["resultType", "ttlMs", "cacheScope"] {
        assert!(result.get(field).is_none(), "unexpected {field}: {result}");
    }

    server.await.unwrap().unwrap().cancel().await.unwrap();
}

#[tokio::test]
async fn router_calls_keep_legacy_wire_shape() {
    let (server_transport, client_transport) = tokio::io::duplex(4096);
    let server =
        tokio::spawn(async move { router(DefaultHandler, true).serve(server_transport).await });
    let mut client = IntoTransport::<rmcp::RoleClient, _, _>::into_transport(client_transport);

    client
        .send(message(
            r#"{
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-11-25",
                    "capabilities": {},
                    "clientInfo": {"name": "test-client", "version": "0.0.1"}
                }
            }"#,
        ))
        .await
        .unwrap();
    result_value(&mut client).await;

    for (id, method, params) in [
        (2, "tools/call", r#"{"name":"test-tool","arguments":{}}"#),
        (3, "prompts/get", r#"{"name":"test-prompt","arguments":{}}"#),
    ] {
        client
            .send(message(&format!(
                r#"{{"jsonrpc":"2.0","id":{id},"method":"{method}","params":{params}}}"#
            )))
            .await
            .unwrap();
        let result = result_value(&mut client).await;
        assert!(
            result.get("resultType").is_none(),
            "unexpected resultType for {method}: {result}"
        );
        if method == "tools/call" {
            assert!(result.get("structuredContent").is_none(), "{result}");
            assert_eq!(result["content"][0]["text"], r#"["test"]"#);
        }
    }

    server.await.unwrap().unwrap().cancel().await.unwrap();
}

#[tokio::test]
async fn router_answered_requests_apply_metadata_and_version_checks() {
    let (server_transport, client_transport) = tokio::io::duplex(16_384);
    let server = tokio::spawn(async move {
        let mut router = router(ModernOnlyHandler, true);
        router.tool_router.disable_route("test-tool");
        router.serve(server_transport).await
    });
    let mut client = IntoTransport::<rmcp::RoleClient, _, _>::into_transport(client_transport);

    client
        .send(request(
            1,
            "tools/list",
            serde_json::json!({"_meta": complete_meta("2026-07-28", false)}),
        ))
        .await
        .unwrap();
    result_value(&mut client).await;

    let routed_requests = [
        ("tools/list", serde_json::json!({})),
        ("prompts/list", serde_json::json!({})),
        (
            "tools/call",
            serde_json::json!({"name": "test-tool", "arguments": {}}),
        ),
        (
            "prompts/get",
            serde_json::json!({"name": "test-prompt", "arguments": {}}),
        ),
        (
            "tools/call",
            serde_json::json!({"name": "missing-tool", "arguments": {}}),
        ),
    ];

    let mut id = 2;
    for (method, params) in routed_requests {
        client
            .send(request(id, method, params.clone()))
            .await
            .unwrap();
        let error = error_value(&mut client).await;
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS, "{method}: {error:?}");
        assert_eq!(
            error.message,
            "request _meta is missing or has malformed required fields: io.modelcontextprotocol/protocolVersion, io.modelcontextprotocol/clientCapabilities"
        );
        id += 1;

        let mut params = params;
        params
            .as_object_mut()
            .unwrap()
            .insert("_meta".to_string(), complete_meta("2025-11-25", false));
        client.send(request(id, method, params)).await.unwrap();
        let error = error_value(&mut client).await;
        assert_eq!(
            error.code,
            ErrorCode::UNSUPPORTED_PROTOCOL_VERSION,
            "{method}: {error:?}"
        );
        assert_eq!(
            error.data,
            Some(serde_json::json!({
                "requested": "2025-11-25",
                "supported": ["2026-07-28"],
            }))
        );
        id += 1;
    }

    server.await.unwrap().unwrap().cancel().await.unwrap();
}

#[tokio::test]
async fn routed_task_result_requires_client_tasks_capability() {
    for (tasks, expected_error) in [(false, true), (true, false)] {
        let (server_transport, client_transport) = tokio::io::duplex(4096);
        let server = tokio::spawn(async move { task_router().serve(server_transport).await });
        let mut client = IntoTransport::<rmcp::RoleClient, _, _>::into_transport(client_transport);

        client
            .send(request(
                1,
                "tools/call",
                serde_json::json!({
                    "name": "task-tool",
                    "arguments": {},
                    "_meta": complete_meta("2026-07-28", tasks),
                }),
            ))
            .await
            .unwrap();

        if expected_error {
            let error = error_value(&mut client).await;
            assert_eq!(error.code, ErrorCode::MISSING_REQUIRED_CLIENT_CAPABILITY);
        } else {
            match client.receive().await.unwrap() {
                ServerJsonRpcMessage::Response(response) => {
                    assert!(matches!(response.result, ServerResult::CreateTaskResult(_)));
                }
                response => panic!("expected task response, got {response:?}"),
            }
        }

        server.await.unwrap().unwrap().cancel().await.unwrap();
    }
}

#[tokio::test]
async fn router_answered_requests_allow_legacy_sessions_without_request_meta() {
    let (server_transport, client_transport) = tokio::io::duplex(16_384);
    let server =
        tokio::spawn(async move { router(DefaultHandler, true).serve(server_transport).await });
    let mut client = IntoTransport::<rmcp::RoleClient, _, _>::into_transport(client_transport);

    client
        .send(message(
            r#"{
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-11-25",
                    "capabilities": {},
                    "clientInfo": {"name": "test-client", "version": "0.0.1"}
                }
            }"#,
        ))
        .await
        .unwrap();
    result_value(&mut client).await;

    for (id, method, params) in [
        (2, "tools/list", serde_json::json!({})),
        (3, "prompts/list", serde_json::json!({})),
        (
            4,
            "tools/call",
            serde_json::json!({"name": "test-tool", "arguments": {}}),
        ),
        (
            5,
            "prompts/get",
            serde_json::json!({"name": "test-prompt", "arguments": {}}),
        ),
    ] {
        client.send(request(id, method, params)).await.unwrap();
        match client.receive().await.unwrap() {
            ServerJsonRpcMessage::Response(_) => {}
            response => panic!("expected legacy response for {method}, got {response:?}"),
        }
    }

    server.await.unwrap().unwrap().cancel().await.unwrap();
}
