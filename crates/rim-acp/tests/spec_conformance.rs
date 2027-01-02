use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rim_acp::protocol::{
    encode_authenticate_request, encode_empty_ok_response, encode_error_response,
    encode_fs_read_response, encode_initialize_request, encode_permission_cancelled_response,
    encode_permission_selected_response, encode_session_cancel_notification,
    encode_session_new_request, encode_session_prompt_text_request,
    encode_set_config_option_request, encode_set_mode_request, encode_set_model_request,
    encode_terminal_create_response, encode_terminal_output_response,
    encode_terminal_wait_response, parse_inbound_line, parse_init_result, parse_rpc_id,
    parse_session_new_result, slice_text_lines,
};
use rim_acp::{
    AcpFsHost, AcpSessionState, CLIENT_NAME, ContentBlock, ERR_INTERNAL_ERROR,
    ERR_METHOD_NOT_FOUND, ERR_REQUEST_CANCELLED, EnvVariable, FsHostError, FsWriteOutcome,
    InboundMessage, PermissionMode, ProbeError, RequestId, SessionConfig, SessionId, SessionUpdate,
    StopReason, StreamItem, TerminalExitStatus, ToolCallLocation, ToolCallStatus, ToolDiff,
    ToolKind, WorkerEvent, append_ring_output, canonicalize_cwd, probe_agent, spawn_session,
    write_text_file_atomic,
};
use serde_json::Value;

fn parse_json(s: &str) -> Value {
    serde_json::from_str(s).expect("valid json")
}

fn is_invalid_params(line: &str) -> bool {
    matches!(parse_inbound_line(line), InboundMessage::InvalidParams { .. })
}

#[test]
fn rule_01_to_08_wire_format_encoders_match_official_v1_schema() {
    let init_val = parse_json(&encode_initialize_request(1));
    assert_eq!(init_val["jsonrpc"], "2.0");
    assert_eq!(init_val["id"], 1);
    assert_eq!(init_val["method"], "initialize");
    let init_p = &init_val["params"];
    assert_eq!(init_p["protocolVersion"], 1);
    assert_eq!(init_p["clientCapabilities"]["fs"]["readTextFile"], true);
    assert_eq!(init_p["clientCapabilities"]["fs"]["writeTextFile"], true);
    assert_eq!(init_p["clientCapabilities"]["terminal"], true);
    assert_eq!(init_p["clientInfo"]["name"], CLIENT_NAME);
    assert!(!init_p["clientInfo"]["version"].as_str().unwrap().is_empty());

    let auth_val = parse_json(&encode_authenticate_request(2, "oauth"));
    assert_eq!(auth_val["jsonrpc"], "2.0");
    assert_eq!(auth_val["id"], 2);
    assert_eq!(auth_val["method"], "authenticate");
    assert_eq!(auth_val["params"]["methodId"], "oauth");

    let sn_val = parse_json(&encode_session_new_request(3, "/abs/work"));
    assert_eq!(sn_val["method"], "session/new");
    assert_eq!(sn_val["params"]["cwd"], "/abs/work");
    assert_eq!(sn_val["params"]["mcpServers"], serde_json::json!([]));

    let pr_val = parse_json(&encode_session_prompt_text_request(4, "s-1", "hello"));
    assert_eq!(pr_val["method"], "session/prompt");
    assert_eq!(pr_val["params"]["sessionId"], "s-1");
    let blocks = pr_val["params"]["prompt"].as_array().unwrap();
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0]["type"], "text");
    assert_eq!(blocks[0]["text"], "hello");

    let can_val = parse_json(&encode_session_cancel_notification("s-1"));
    assert_eq!(can_val["jsonrpc"], "2.0");
    assert!(can_val.get("id").is_none());
    assert_eq!(can_val["method"], "session/cancel");
    assert_eq!(can_val["params"]["sessionId"], "s-1");

    let sc_val = parse_json(&encode_set_config_option_request(5, "s-1", "effort", "high"));
    assert_eq!(sc_val["method"], "session/set_config_option");
    assert_eq!(sc_val["params"]["sessionId"], "s-1");
    assert_eq!(sc_val["params"]["configId"], "effort");
    assert_eq!(sc_val["params"]["value"], "high");

    let sm_val = parse_json(&encode_set_mode_request(6, "s-1", "plan"));
    assert_eq!(sm_val["method"], "session/set_mode");
    assert_eq!(sm_val["params"]["sessionId"], "s-1");
    assert_eq!(sm_val["params"]["modeId"], "plan");

    let smod_val = parse_json(&encode_set_model_request(7, "s-1", "model-x"));
    assert_eq!(smod_val["method"], "session/set_model");
    assert_eq!(smod_val["params"]["sessionId"], "s-1");
    assert_eq!(smod_val["params"]["modelId"], "model-x");

    let psel = parse_json(&encode_permission_selected_response(
        &RequestId::Str("perm-7".to_owned()),
        "allow_once",
    ));
    assert_eq!(parse_rpc_id(&psel), Some(RequestId::Str("perm-7".to_owned())));
    assert_eq!(psel["result"]["outcome"]["outcome"], "selected");
    assert_eq!(psel["result"]["outcome"]["optionId"], "allow_once");

    let pcan = parse_json(&encode_permission_cancelled_response(&RequestId::Int(42)));
    assert_eq!(parse_rpc_id(&pcan), Some(RequestId::Int(42)));
    assert_eq!(pcan["result"]["outcome"]["outcome"], "cancelled");

    let fsr = parse_json(&encode_fs_read_response(
        &RequestId::Str("r-1".to_owned()),
        "abc\n",
    ));
    assert_eq!(parse_rpc_id(&fsr), Some(RequestId::Str("r-1".to_owned())));
    assert_eq!(fsr["result"]["content"], "abc\n");

    let empty_ok = parse_json(&encode_empty_ok_response(&RequestId::Str("w-1".to_owned())));
    assert_eq!(parse_rpc_id(&empty_ok), Some(RequestId::Str("w-1".to_owned())));
    assert_eq!(empty_ok["result"], serde_json::json!({}));

    let tc_resp = parse_json(&encode_terminal_create_response(&RequestId::Int(9), "term-1"));
    assert_eq!(tc_resp["result"]["terminalId"], "term-1");

    let to_run = parse_json(&encode_terminal_output_response(
        &RequestId::Str("to-1".to_owned()),
        "hi",
        false,
        None,
    ));
    assert_eq!(to_run["result"]["output"], "hi");
    assert_eq!(to_run["result"]["truncated"], false);
    assert!(to_run["result"].get("exitStatus").is_none());

    let killed_st = TerminalExitStatus {
        exit_code: None,
        signal: Some("SIGKILL".to_owned()),
    };
    let to_done = parse_json(&encode_terminal_output_response(
        &RequestId::Int(10),
        "tail",
        true,
        Some(&killed_st),
    ));
    assert_eq!(to_done["result"]["truncated"], true);
    assert!(to_done["result"]["exitStatus"]["exitCode"].is_null());
    assert_eq!(to_done["result"]["exitStatus"]["signal"], "SIGKILL");

    let ok_st = TerminalExitStatus {
        exit_code: Some(0),
        signal: None,
    };
    let tw_resp = parse_json(&encode_terminal_wait_response(
        &RequestId::Str("tw-1".to_owned()),
        &ok_st,
    ));
    assert_eq!(tw_resp["result"]["exitCode"], 0);
    assert!(tw_resp["result"]["signal"].is_null());

    let err_resp = parse_json(&encode_error_response(
        &RequestId::Str("e-1".to_owned()),
        ERR_METHOD_NOT_FOUND,
        "Method not found",
    ));
    assert_eq!(parse_rpc_id(&err_resp), Some(RequestId::Str("e-1".to_owned())));
    assert_eq!(err_resp["error"]["code"], ERR_METHOD_NOT_FOUND);
    assert_eq!(err_resp["error"]["message"], "Method not found");
}

#[test]
fn rule_09_to_13_decoders_cover_all_v1_updates_tool_kinds_statuses_and_groups() {
    let init_line = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentInfo":{"name":"SpecAgent","version":"2.0.0","_meta":{"x":1}},"agentCapabilities":{"loadSession":true,"promptCapabilities":{"image":true,"audio":false,"embeddedContext":true}},"authMethods":[{"id":"term_only","name":"Terminal","type":"terminal"},{"id":"future_auth","name":"Future","type":"oauth_browser"},{"id":"api_key","name":"API Key"},{"id":"agent_explicit","name":"Agent Explicit","type":"agent"}],"_meta":{"vendor":true}}}"#;
    match parse_inbound_line(init_line) {
        InboundMessage::ResponseOk {
            id: RequestId::Int(1),
            result,
        } => {
            let r = parse_init_result(&result);
            assert_eq!(r.protocol_version, 1);
            assert_eq!(r.agent_name, "SpecAgent");
            assert_eq!(r.agent_version, "2.0.0");
            assert!(r.supports_load_session);
            assert!(r.supports_image);
            assert!(r.supports_embedded_context);
            assert_eq!(r.auth_methods, vec!["api_key", "agent_explicit"]);
        }
        other => panic!("unexpected: {other:?}"),
    }

    let init_no_info = parse_init_result(&parse_json(r#"{"protocolVersion":1}"#));
    assert_eq!(init_no_info.protocol_version, 1);
    assert!(init_no_info.agent_name.is_empty());
    assert!(init_no_info.agent_version.is_empty());

    let init_missing_ver = parse_init_result(&parse_json(r#"{"agentInfo":null}"#));
    assert_eq!(init_missing_ver.protocol_version, 0);

    let new_sess_line = r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"sess-spec","configOptions":[{"id":"tier","name":"Tier","category":"_custom","type":"select","currentValue":"std","options":[{"group":"g1","name":"Standard","options":[{"value":"std","name":"Std","description":"Base"}]},{"group":"g2","name":"Pro","options":[{"value":"pro","name":"Pro"}]}]},{"id":"fast","name":"Fast","category":"speed","type":"boolean","currentValue":true},{"id":"ctx","name":"Context","category":"model_config","type":"select","currentValue":"200k","options":[{"value":"200k","name":"200K"}]},{"id":"effort","name":"Effort","category":"thought_level","type":"select","currentValue":"high","options":[{"value":"high","name":"High"}]}],"models":{"currentModelId":"m1","availableModels":[{"modelId":"m1","name":"Model 1"},{"modelId":"m2","name":"Model 2"}]},"_meta":{"trace":"abc"}}}"#;
    match parse_inbound_line(new_sess_line) {
        InboundMessage::ResponseOk { result, .. } => {
            let sr = parse_session_new_result(&result);
            assert_eq!(sr.remote_session_id, "sess-spec");
            assert_eq!(sr.config_options.len(), 4);
            assert_eq!(sr.config_options[0].id, "tier");
            assert_eq!(sr.config_options[0].options.len(), 2);
            assert_eq!(sr.config_options[0].options[0].value, "std");
            assert_eq!(sr.config_options[0].options[1].value, "pro");
            assert_eq!(sr.config_options[1].id, "ctx");
            assert_eq!(sr.config_options[1].category, "model_config");
            assert_eq!(sr.config_options[2].id, "effort");
            assert_eq!(sr.config_options[2].category, "thought_level");
            assert_eq!(sr.config_options[3].id, "model");
            assert!(sr.config_options[3].synthesized);
            assert_eq!(sr.config_options[3].current_value, "m1");
        }
        other => panic!("unexpected: {other:?}"),
    }

    assert_eq!(ToolKind::from_wire("read"), ToolKind::Read);
    assert_eq!(ToolKind::from_wire("edit"), ToolKind::Edit);
    assert_eq!(ToolKind::from_wire("delete"), ToolKind::Delete);
    assert_eq!(ToolKind::from_wire("move"), ToolKind::Move);
    assert_eq!(ToolKind::from_wire("search"), ToolKind::Search);
    assert_eq!(ToolKind::from_wire("execute"), ToolKind::Execute);
    assert_eq!(ToolKind::from_wire("think"), ToolKind::Think);
    assert_eq!(ToolKind::from_wire("fetch"), ToolKind::Fetch);
    assert_eq!(ToolKind::from_wire("switch_mode"), ToolKind::SwitchMode);
    assert_eq!(ToolKind::from_wire("other"), ToolKind::Other);

    assert_eq!(ToolCallStatus::from_wire("pending"), ToolCallStatus::Pending);
    assert_eq!(
        ToolCallStatus::from_wire("in_progress"),
        ToolCallStatus::InProgress
    );
    assert_eq!(
        ToolCallStatus::from_wire("completed"),
        ToolCallStatus::Completed
    );
    assert_eq!(ToolCallStatus::from_wire("failed"), ToolCallStatus::Failed);

    assert!(matches!(
        parse_inbound_line(r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"u-hi"},"_meta":{"m":1}}}}"#),
        InboundMessage::SessionUpdate { update: SessionUpdate::UserMessageChunk { text }, .. } if text == "u-hi"
    ));
    assert!(matches!(
        parse_inbound_line(r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"a-hi"}}}}"#),
        InboundMessage::SessionUpdate { update: SessionUpdate::AgentMessageChunk { text }, .. } if text == "a-hi"
    ));
    assert!(matches!(
        parse_inbound_line(r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"t-hi"}}}}"#),
        InboundMessage::SessionUpdate { update: SessionUpdate::AgentThoughtChunk { text }, .. } if text == "t-hi"
    ));

    let tc_line = r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"tool_call","toolCallId":"tc-1","title":"Switch mode","kind":"switch_mode","status":"in_progress","locations":[{"path":"/abs/a.rs","line":12}]}}}"#;
    match parse_inbound_line(tc_line) {
        InboundMessage::SessionUpdate {
            update: SessionUpdate::ToolCall(upd),
            ..
        } => {
            assert_eq!(upd.tool_call_id, "tc-1");
            assert_eq!(upd.kind, Some(ToolKind::SwitchMode));
            assert_eq!(upd.status, Some(ToolCallStatus::InProgress));
            assert!(upd.has_locations);
            assert_eq!(
                upd.locations,
                vec![ToolCallLocation {
                    path: "/abs/a.rs".to_owned(),
                    line: Some(12),
                }]
            );
            assert!(!upd.has_content);
        }
        other => panic!("unexpected: {other:?}"),
    }

    let tcu_line = r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"tool_call_update","toolCallId":"tc-1","title":null,"kind":null,"status":"completed","content":[{"type":"content","content":{"type":"text","text":"done"}},{"type":"diff","path":"/abs/new.rs","oldText":null,"newText":"hi\n"},{"type":"diff","path":"/abs/empty.rs","oldText":"","newText":"first\n"},{"type":"diff","path":"/abs/old.rs","oldText":"a\n","newText":"b\n"},{"type":"terminal","terminalId":"term-9"}]}}}"#;
    match parse_inbound_line(tcu_line) {
        InboundMessage::SessionUpdate {
            update: SessionUpdate::ToolCallUpdate(upd),
            ..
        } => {
            assert!(upd.title.is_none());
            assert!(upd.kind.is_none());
            assert_eq!(upd.status, Some(ToolCallStatus::Completed));
            assert!(upd.has_content);
            assert!(!upd.has_locations);
            assert_eq!(upd.content_text, "done");
            assert_eq!(upd.diffs.len(), 3);
            assert_eq!(upd.diffs[0].old_text, None);
            assert_eq!(upd.diffs[1].old_text, Some(String::new()));
            assert_eq!(upd.diffs[2].old_text, Some("a\n".to_owned()));
            assert_eq!(upd.terminal_id, Some("term-9".to_owned()));
        }
        other => panic!("unexpected: {other:?}"),
    }

    assert!(matches!(
        parse_inbound_line(r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"available_commands_update","availableCommands":[{"name":"review","description":"Review diff","input":{"hint":"branch"}}]}}}"#),
        InboundMessage::SessionUpdate { update: SessionUpdate::AvailableCommands { commands }, .. }
            if commands.len() == 1 && commands[0].name == "review" && commands[0].input_hint == "branch"
    ));

    assert!(matches!(
        parse_inbound_line(r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"current_mode_update","currentModeId":"architect"}}}"#),
        InboundMessage::SessionUpdate { update: SessionUpdate::CurrentMode { mode_id }, .. } if mode_id == "architect"
    ));

    assert!(matches!(
        parse_inbound_line(r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"current_model_update","currentModelId":"claude-x"}}}"#),
        InboundMessage::SessionUpdate { update: SessionUpdate::CurrentModel { model_id }, .. } if model_id == "claude-x"
    ));

    assert!(matches!(
        parse_inbound_line(r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"config_option_update","configOptions":[{"id":"model","name":"Model","category":"model","type":"select","currentValue":"b","options":[{"group":"fast","name":"Fast","options":[{"value":"a","name":"A"}]},{"group":"deep","name":"Deep","options":[{"value":"b","name":"B"}]}]}]}}}"#),
        InboundMessage::SessionUpdate { update: SessionUpdate::ConfigOptions { options }, .. }
            if options.len() == 1 && options[0].options.len() == 2 && options[0].current_value == "b"
    ));

    assert!(matches!(
        parse_inbound_line(r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"usage_update","used":5000,"size":65536,"cost":{"amount":0.045,"currency":"USD"},"_meta":{"turn":3}}}}"#),
        InboundMessage::SessionUpdate { update: SessionUpdate::Usage(usage), .. }
            if usage.used == 5000 && usage.size == 65536 && usage.cost_amount.as_deref() == Some("0.045") && usage.cost_currency.as_deref() == Some("USD")
    ));

    assert!(matches!(
        parse_inbound_line(r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"session_info_update","title":"Renamed","updatedAt":"2026-12-31T00:00:00Z"}}}"#),
        InboundMessage::SessionUpdate { update: SessionUpdate::SessionInfo { title, has_title: true, updated_at, has_updated_at: true }, .. }
            if title.as_deref() == Some("Renamed") && updated_at.as_deref() == Some("2026-12-31T00:00:00Z")
    ));

    assert!(matches!(
        parse_inbound_line(r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"session_info_update","title":null}}}"#),
        InboundMessage::SessionUpdate { update: SessionUpdate::SessionInfo { title: None, has_title: true, has_updated_at: false, .. }, .. }
    ));

    assert!(matches!(
        parse_inbound_line(r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"plan_update","plan":{"type":"markdown","content":"Plan"}}}}"#),
        InboundMessage::SessionUpdate { update: SessionUpdate::Unknown { kind }, .. } if kind == "plan_update"
    ));

    assert!(matches!(
        parse_inbound_line(r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"future_vendor_update","payload":1}}}"#),
        InboundMessage::SessionUpdate { update: SessionUpdate::Unknown { kind }, .. } if kind == "future_vendor_update"
    ));

    assert!(matches!(
        parse_inbound_line(r#"{"jsonrpc":"2.0","method":"$/progress","params":{"token":1}}"#),
        InboundMessage::Ignored
    ));

    assert!(matches!(
        parse_inbound_line(r#"{"jsonrpc":"2.0","id":"req-str-1","method":"elicitation/create","params":{}}"#),
        InboundMessage::UnsupportedRequest { id: RequestId::Str(id), method } if id == "req-str-1" && method == "elicitation/create"
    ));

    match parse_inbound_line(
        r#"{"jsonrpc":"2.0","id":"tc-str","method":"terminal/create","params":{"sessionId":"s","command":"echo","args":["hi"],"cwd":"/tmp","env":[{"name":"K","value":"V"}],"outputByteLimit":64,"_meta":{}}}"#,
    ) {
        InboundMessage::TerminalCreate {
            id: RequestId::Str(id),
            command,
            args,
            cwd,
            env,
            output_byte_limit,
            ..
        } => {
            assert_eq!(id, "tc-str");
            assert_eq!(command, "echo");
            assert_eq!(args, vec!["hi"]);
            assert_eq!(cwd.as_deref(), Some("/tmp"));
            assert_eq!(
                env,
                vec![EnvVariable {
                    name: "K".to_owned(),
                    value: "V".to_owned(),
                }]
            );
            assert_eq!(output_byte_limit, Some(64));
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn rule_14_and_15_fs_line_slicing_and_terminal_utf8_truncation() {
    let txt = "L1\nL2\nL3\nL4\n";
    assert_eq!(slice_text_lines(txt, None, None), txt);
    assert_eq!(slice_text_lines(txt, Some(1), Some(1)), "L1\n");
    assert_eq!(slice_text_lines(txt, Some(2), Some(2)), "L2\nL3\n");
    assert_eq!(slice_text_lines(txt, Some(2), None), "L2\nL3\nL4\n");
    assert_eq!(slice_text_lines(txt, None, Some(2)), "L1\nL2\n");
    assert_eq!(slice_text_lines(txt, Some(1), Some(0)), "");
    assert_eq!(slice_text_lines(txt, None, Some(0)), "");
    assert_eq!(slice_text_lines(txt, Some(5), Some(2)), "");
    assert_eq!(slice_text_lines("a\nb\nc", Some(3), Some(1)), "c");
    assert_eq!(slice_text_lines("a\nb\nc\n", Some(2), Some(u64::MAX)), "b\nc\n");

    let mut buf1 = Vec::new();
    let mut trunc1 = false;
    append_ring_output(&mut buf1, "a🎉b".as_bytes(), 4, &mut trunc1);
    assert!(trunc1);
    assert!(std::str::from_utf8(&buf1).is_ok());
    assert!(buf1.len() <= 4);
    assert_eq!(std::str::from_utf8(&buf1).unwrap(), "b");

    let mut buf2 = Vec::new();
    let mut trunc2 = false;
    append_ring_output(&mut buf2, "a🎉b".as_bytes(), 5, &mut trunc2);
    assert!(trunc2);
    assert_eq!(std::str::from_utf8(&buf2).unwrap(), "🎉b");

    let mut buf3 = Vec::new();
    let mut trunc3 = false;
    append_ring_output(&mut buf3, "héllo".as_bytes(), 5, &mut trunc3);
    append_ring_output(&mut buf3, "✓ok".as_bytes(), 4, &mut trunc3);
    assert!(trunc3);
    assert!(buf3.len() <= 4);
    assert_eq!(std::str::from_utf8(&buf3).unwrap(), "ok");

    let mut buf4 = Vec::new();
    let mut trunc4 = false;
    append_ring_output(&mut buf4, b"hello", 0, &mut trunc4);
    assert!(trunc4);
    assert!(buf4.is_empty());
}

#[test]
fn rule_19_and_20_rpc_id_edge_cases_and_strict_32602_validation() {
    let r_zero = parse_json(&encode_empty_ok_response(&RequestId::Int(0)));
    assert_eq!(parse_rpc_id(&r_zero), Some(RequestId::Int(0)));

    let r_neg = parse_json(&encode_error_response(&RequestId::Int(-42), -32602, "bad"));
    assert_eq!(parse_rpc_id(&r_neg), Some(RequestId::Int(-42)));

    let esc_id = "req\"1\\a\nb";
    let r_esc = parse_json(&encode_fs_read_response(
        &RequestId::Str(esc_id.to_owned()),
        "ok",
    ));
    assert_eq!(parse_rpc_id(&r_esc), Some(RequestId::Str(esc_id.to_owned())));

    assert!(matches!(
        parse_inbound_line(r#"{"jsonrpc":"2.0","id":0,"result":null}"#),
        InboundMessage::ResponseOk { id: RequestId::Int(0), result } if result.is_null()
    ));

    assert!(matches!(
        parse_inbound_line(r#"{"jsonrpc":"2.0","id":-7,"error":{"code":-32002,"message":"Not found","data":{"path":"/x"}}}"#),
        InboundMessage::ResponseErr { id: RequestId::Int(-7), code: -32002, message, data: Some(_) } if message == "Not found"
    ));

    assert!(matches!(
        parse_inbound_line(r#"{"jsonrpc":"2.0","id":9,"error":{"message":"malformed"}}"#),
        InboundMessage::ResponseErr { id: RequestId::Int(9), code, .. } if code == ERR_INTERNAL_ERROR
    ));

    assert!(matches!(
        parse_inbound_line(r#"{"jsonrpc":"2.0","id":5,"method":"","params":{}}"#),
        InboundMessage::UnsupportedRequest { id: RequestId::Int(5), method } if method.is_empty()
    ));

    assert!(is_invalid_params(r#"{"jsonrpc":"2.0","id":0,"method":"fs/read_text_file","params":{"sessionId":"s","path":"rel/a.txt"}}"#));
    assert!(is_invalid_params(r#"{"jsonrpc":"2.0","id":1,"method":"fs/read_text_file","params":{"sessionId":"s","path":""}}"#));
    assert!(is_invalid_params(r#"{"jsonrpc":"2.0","id":2,"method":"fs/read_text_file","params":{"path":"/abs/a.txt"}}"#));
    assert!(is_invalid_params(r#"{"jsonrpc":"2.0","id":3,"method":"fs/read_text_file","params":{"sessionId":"s","path":"/abs/a.txt","line":0}}"#));
    assert!(is_invalid_params(r#"{"jsonrpc":"2.0","id":4,"method":"fs/read_text_file","params":{"sessionId":"s","path":"/abs/a.txt","line":-1}}"#));
    assert!(is_invalid_params(r#"{"jsonrpc":"2.0","id":5,"method":"fs/read_text_file","params":{"sessionId":"s","path":"/abs/a.txt","line":"1"}}"#));
    assert!(is_invalid_params(r#"{"jsonrpc":"2.0","id":6,"method":"fs/read_text_file","params":{"sessionId":"s","path":"/abs/a.txt","limit":-5}}"#));
    assert!(is_invalid_params(r#"{"jsonrpc":"2.0","id":7,"method":"fs/read_text_file","params":{"sessionId":"s","path":"/abs/a.txt","limit":true}}"#));
    assert!(is_invalid_params(r#"{"jsonrpc":"2.0","id":8,"method":"fs/read_text_file","params":[]}"#));

    assert!(matches!(
        parse_inbound_line(r#"{"jsonrpc":"2.0","id":0,"method":"fs/read_text_file","params":{"sessionId":"s","path":"/abs/a.txt","line":null,"limit":null}}"#),
        InboundMessage::FsReadTextFile { id: RequestId::Int(0), path, line: None, limit: None, .. } if path == "/abs/a.txt"
    ));

    assert!(is_invalid_params(r#"{"jsonrpc":"2.0","id":10,"method":"fs/write_text_file","params":{"sessionId":"s","path":"rel.txt","content":"x"}}"#));
    assert!(is_invalid_params(r#"{"jsonrpc":"2.0","id":11,"method":"fs/write_text_file","params":{"sessionId":"s","path":"/abs/a.txt"}}"#));
    assert!(is_invalid_params(r#"{"jsonrpc":"2.0","id":12,"method":"fs/write_text_file","params":{"sessionId":"s","path":"/abs/a.txt","content":123}}"#));
    assert!(is_invalid_params(r#"{"jsonrpc":"2.0","id":13,"method":"fs/write_text_file","params":{"path":"/abs/a.txt","content":"x"}}"#));

    assert!(is_invalid_params(r#"{"jsonrpc":"2.0","id":20,"method":"terminal/create","params":{"sessionId":"s","command":""}}"#));
    assert!(is_invalid_params(r#"{"jsonrpc":"2.0","id":21,"method":"terminal/create","params":{"sessionId":"s","command":"echo","cwd":"rel/dir"}}"#));
    assert!(is_invalid_params(r#"{"jsonrpc":"2.0","id":22,"method":"terminal/create","params":{"sessionId":"s","command":"echo","args":[123]}}"#));
    assert!(is_invalid_params(r#"{"jsonrpc":"2.0","id":23,"method":"terminal/create","params":{"sessionId":"s","command":"echo","env":[{"name":"K"}]}}"#));
    assert!(is_invalid_params(r#"{"jsonrpc":"2.0","id":24,"method":"terminal/create","params":{"sessionId":"s","command":"echo","outputByteLimit":-10}}"#));
    assert!(is_invalid_params(r#"{"jsonrpc":"2.0","id":25,"method":"terminal/output","params":{"sessionId":"s"}}"#));
    assert!(is_invalid_params(r#"{"jsonrpc":"2.0","id":26,"method":"terminal/wait_for_exit","params":{"terminalId":"t1"}}"#));
    assert!(is_invalid_params(r#"{"jsonrpc":"2.0","id":27,"method":"terminal/kill","params":{"sessionId":"s","terminalId":""}}"#));
    assert!(is_invalid_params(r#"{"jsonrpc":"2.0","id":28,"method":"terminal/release","params":null}"#));

    assert!(matches!(
        parse_inbound_line(r#"{"jsonrpc":"2.0","id":-1,"method":"terminal/create","params":{"sessionId":"s","command":"echo","args":[],"cwd":null,"env":null,"outputByteLimit":null}}"#),
        InboundMessage::TerminalCreate { id: RequestId::Int(-1), command, args, cwd: None, env, output_byte_limit: None, .. }
            if command == "echo" && args.is_empty() && env.is_empty()
    ));

    assert!(is_invalid_params(r#"{"jsonrpc":"2.0","id":30,"method":"session/request_permission","params":{"sessionId":"s","options":[]}}"#));
    assert!(is_invalid_params(r#"{"jsonrpc":"2.0","id":31,"method":"session/request_permission","params":{"sessionId":"s","toolCall":{},"options":[]}}"#));
    assert!(is_invalid_params(r#"{"jsonrpc":"2.0","id":32,"method":"session/request_permission","params":{"sessionId":"s","toolCall":{"toolCallId":"tc1"},"options":[{"optionId":"a"}]}}"#));
}

#[test]
fn rule_21_tool_call_update_partial_patch_collection_replacement_and_session_state() {
    let mut sess = AcpSessionState::new(SessionId(700));

    let init_tc = parse_inbound_line(
        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"tool_call","toolCallId":"tc-patch","title":"Patch file","kind":"edit","status":"in_progress","content":[{"type":"content","content":{"type":"text","text":"starting"}},{"type":"diff","path":"/abs/a.rs","oldText":"old\n","newText":"new1\nnew2\n"},{"type":"terminal","terminalId":"term-1"}],"locations":[{"path":"/abs/a.rs","line":7}]}}}"#,
    );
    let InboundMessage::SessionUpdate { update, .. } = init_tc else {
        panic!("expected session update");
    };
    sess.apply_update(update, 100);

    let omit_upd = parse_inbound_line(
        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"tool_call_update","toolCallId":"tc-patch"}}}"#,
    );
    let InboundMessage::SessionUpdate { update, .. } = omit_upd else {
        panic!("expected session update");
    };
    sess.apply_update(update, 200);

    let null_upd = parse_inbound_line(
        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"tool_call_update","toolCallId":"tc-patch","title":null,"kind":null,"status":null,"content":null,"locations":null}}}"#,
    );
    let InboundMessage::SessionUpdate { update, .. } = null_upd else {
        panic!("expected session update");
    };
    sess.apply_update(update, 300);

    assert_eq!(sess.items.len(), 1);
    match &sess.items[0] {
        StreamItem::ToolCall {
            title,
            kind,
            status,
            content_text,
            diffs,
            terminal_id,
            added_lines,
            deleted_lines,
            locations,
            ..
        } => {
            assert_eq!(title, "Patch file");
            assert_eq!(*kind, ToolKind::Edit);
            assert_eq!(*status, ToolCallStatus::InProgress);
            assert_eq!(content_text, "starting");
            assert_eq!(diffs.len(), 1);
            assert_eq!(*added_lines, 2);
            assert_eq!(*deleted_lines, 1);
            assert_eq!(terminal_id.as_deref(), Some("term-1"));
            assert_eq!(locations.len(), 1);
            assert_eq!(locations[0].path, "/abs/a.rs");
            assert_eq!(locations[0].line, Some(7));
        }
        other => panic!("unexpected: {other:?}"),
    }

    let repl_content = parse_inbound_line(
        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"tool_call_update","toolCallId":"tc-patch","status":"completed","content":[{"type":"content","content":{"type":"text","text":"finished"}}]}}}"#,
    );
    let InboundMessage::SessionUpdate { update, .. } = repl_content else {
        panic!("expected session update");
    };
    sess.apply_update(update, 400);

    match &sess.items[0] {
        StreamItem::ToolCall {
            title,
            kind,
            status,
            content_text,
            diffs,
            terminal_id,
            added_lines,
            deleted_lines,
            locations,
            ..
        } => {
            assert_eq!(title, "Patch file");
            assert_eq!(*kind, ToolKind::Edit);
            assert_eq!(*status, ToolCallStatus::Completed);
            assert_eq!(content_text, "finished");
            assert!(diffs.is_empty());
            assert!(terminal_id.is_none());
            assert_eq!(*added_lines, 0);
            assert_eq!(*deleted_lines, 0);
            assert_eq!(locations.len(), 1);
        }
        other => panic!("unexpected: {other:?}"),
    }

    let clear_upd = parse_inbound_line(
        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"tool_call_update","toolCallId":"tc-patch","content":[],"locations":[]}}}"#,
    );
    let InboundMessage::SessionUpdate { update, .. } = clear_upd else {
        panic!("expected session update");
    };
    sess.apply_update(update, 500);

    match &sess.items[0] {
        StreamItem::ToolCall {
            content_text,
            diffs,
            terminal_id,
            locations,
            ..
        } => {
            assert!(content_text.is_empty());
            assert!(diffs.is_empty());
            assert!(terminal_id.is_none());
            assert!(locations.is_empty());
        }
        other => panic!("unexpected: {other:?}"),
    }

    let plan_msg = parse_inbound_line(
        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"plan","entries":[{"content":"Task 1","priority":"high","status":"in_progress"}]}}}"#,
    );
    let InboundMessage::SessionUpdate { update, .. } = plan_msg else {
        panic!("expected plan");
    };
    sess.apply_update(update, 600);
    assert_eq!(sess.plan.len(), 1);

    let plan_upd_msg = parse_inbound_line(
        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"plan_update","plan":{"type":"markdown","content":"ignore"}}}}"#,
    );
    let InboundMessage::SessionUpdate { update, .. } = plan_upd_msg else {
        panic!("expected unknown");
    };
    sess.apply_update(update, 700);
    assert_eq!(sess.plan.len(), 1);

    let sn = parse_session_new_result(&parse_json(
        r#"{"sessionId":"s","configOptions":[{"id":"tier","name":"Tier","type":"select","currentValue":"std","options":[{"value":"std","name":"Std"}]}],"modes":{"currentModeId":"code","availableModes":[{"id":"code","name":"Code"}]},"models":{"currentModelId":"m1","availableModels":[{"modelId":"m1","name":"M1"}]}}"#,
    ));
    let init = parse_init_result(&parse_json(r#"{"protocolVersion":1}"#));
    sess.apply_ready(&init, &sn);
    assert_eq!(sess.config_options.len(), 3);
    let cfg_upd = parse_inbound_line(
        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"config_option_update","configOptions":[{"id":"tier","name":"Tier","type":"select","currentValue":"pro","options":[{"value":"pro","name":"Pro"}]}]}}}"#,
    );
    let InboundMessage::SessionUpdate { update, .. } = cfg_upd else {
        panic!("expected config_option_update");
    };
    sess.apply_update(update, 800);
    assert_eq!(sess.config_options.len(), 3);
    assert!(sess.config_options.iter().any(|o| o.id == "mode" && o.synthesized));
    assert!(sess.config_options.iter().any(|o| o.id == "model" && o.synthesized));

    sess.record_diff_edit(&ToolDiff {
        path: "/abs/brand_new.rs".to_owned(),
        old_text: None,
        new_text: "fn main() {}\n".to_owned(),
    });
    sess.record_fs_write("/abs/empty_existing.rs", Some(String::new()), "pub const X: u8 = 1;\n");
    let new_entry = sess
        .edited_files
        .iter()
        .find(|e| e.path == "/abs/brand_new.rs")
        .unwrap();
    assert!(new_entry.created_file);
    assert_eq!(new_entry.baseline, None);
    let existing_entry = sess
        .edited_files
        .iter()
        .find(|e| e.path == "/abs/empty_existing.rs")
        .unwrap();
    assert!(!existing_entry.created_file);
    assert_eq!(existing_entry.baseline, Some(String::new()));
}

#[tokio::test]
async fn rule_16_to_18_strict_schema_validating_mock_agent_e2e() {
    let abs_cwd = canonicalize_cwd(Path::new("."));

    let mock_py = r#"
import sys, json
def send(o):
  sys.stdout.write(json.dumps(o) + '\n')
  sys.stdout.flush()
def recv():
  l = sys.stdin.readline()
  return json.loads(l) if l else None
def expect_req(m, meth):
  assert m is not None, 'EOF waiting for ' + meth
  assert m.get('jsonrpc') == '2.0'
  assert isinstance(m.get('id'), (int, str))
  assert m.get('method') == meth, f'expected {meth}, got {m}'
  return m['id'], m.get('params', {})
def expect_resp(m, expected_id):
  assert m is not None, 'EOF waiting for resp ' + repr(expected_id)
  assert m.get('jsonrpc') == '2.0'
  assert 'method' not in m
  assert type(m.get('id')) is type(expected_id) and m.get('id') == expected_id, f'id mismatch: {m} vs {expected_id!r}'
  return m

iid, ip = expect_req(recv(), 'initialize')
assert set(ip.keys()) <= {'protocolVersion', 'clientCapabilities', 'clientInfo'}
assert ip['protocolVersion'] == 1
assert ip['clientCapabilities']['fs']['readTextFile'] is True
assert ip['clientCapabilities']['fs']['writeTextFile'] is True
assert ip['clientCapabilities']['terminal'] is True
assert ip['clientInfo']['name'] == 'rim' and isinstance(ip['clientInfo']['version'], str)
send({'jsonrpc':'2.0','id':iid,'result':{'protocolVersion':1,'agentInfo':{'name':'StrictSpecAgent','version':'1.0.0'},'agentCapabilities':{'loadSession':True,'promptCapabilities':{'image':False,'embeddedContext':True}},'authMethods':[{'id':'term_only','name':'Terminal','type':'terminal'},{'id':'token_auth','name':'Token'}]}})

sn1, snp1 = expect_req(recv(), 'session/new')
assert set(snp1.keys()) == {'cwd', 'mcpServers'}
assert isinstance(snp1['cwd'], str) and snp1['cwd'].startswith('/')
assert isinstance(snp1['mcpServers'], list)
send({'jsonrpc':'2.0','id':sn1,'error':{'code':-32000,'message':'Authentication required'}})
aid, ap = expect_req(recv(), 'authenticate')
assert ap['methodId'] == 'token_auth'
send({'jsonrpc':'2.0','id':aid,'result':{}})
sn2, snp2 = expect_req(recv(), 'session/new')
assert snp2['cwd'].startswith('/') and isinstance(snp2['mcpServers'], list)
def grouped_opts(tier_val):
  return [{'id':'tier','name':'Tier','category':'_custom','type':'select','currentValue':tier_val,'options':[{'group':'g1','name':'Base','options':[{'value':'std','name':'Std'}]},{'group':'g2','name':'Plus','options':[{'value':'pro','name':'Pro'}]}]}]
send({'jsonrpc':'2.0','id':sn2,'result':{'sessionId':'spec-s1','configOptions':grouped_opts('std'),'modes':{'currentModeId':'code','availableModes':[{'id':'code','name':'Code'},{'id':'plan','name':'Plan'}]},'models':{'currentModelId':'m1','availableModels':[{'modelId':'m1','name':'M1'},{'modelId':'m2','name':'M2'}]}}})

c1, cp1 = expect_req(recv(), 'session/set_config_option')
assert cp1 == {'sessionId':'spec-s1','configId':'tier','value':'pro'}
send({'jsonrpc':'2.0','id':c1,'result':{'configOptions':grouped_opts('pro')}})
c2, cp2 = expect_req(recv(), 'session/set_config_option')
assert cp2 == {'sessionId':'spec-s1','configId':'mode','value':'plan'}
send({'jsonrpc':'2.0','id':c2,'error':{'code':-32602,'message':'use set_mode'}})
m2, mp2 = expect_req(recv(), 'session/set_mode')
assert mp2 == {'sessionId':'spec-s1','modeId':'plan'}
send({'jsonrpc':'2.0','id':m2,'result':{}})
c3, cp3 = expect_req(recv(), 'session/set_config_option')
assert cp3 == {'sessionId':'spec-s1','configId':'model','value':'m2'}
send({'jsonrpc':'2.0','id':c3,'error':{'code':-32602,'message':'use set_model'}})
md3, mdp3 = expect_req(recv(), 'session/set_model')
assert mdp3 == {'sessionId':'spec-s1','modelId':'m2'}
send({'jsonrpc':'2.0','id':md3,'result':{}})

p1, pp1 = expect_req(recv(), 'session/prompt')
assert pp1['sessionId'] == 'spec-s1' and pp1['prompt'][0]['type'] == 'text'
def upd(u):
  send({'jsonrpc':'2.0','method':'session/update','params':{'sessionId':'spec-s1','update':u,'_meta':{'ok':True}}})
upd({'sessionUpdate':'user_message_chunk','content':{'type':'text','text':'echo'}})
upd({'sessionUpdate':'agent_thought_chunk','content':{'type':'text','text':'planning'}})
upd({'sessionUpdate':'plan','entries':[{'content':'Verify spec','priority':'high','status':'in_progress'}]})
upd({'sessionUpdate':'available_commands_update','availableCommands':[{'name':'check','description':'Run check'}]})
upd({'sessionUpdate':'current_mode_update','currentModeId':'plan'})
upd({'sessionUpdate':'config_option_update','configOptions':grouped_opts('pro')})
upd({'sessionUpdate':'usage_update','used':1024,'size':65536,'cost':{'amount':0.01,'currency':'USD'}})
upd({'sessionUpdate':'tool_call','toolCallId':'tc-mode','title':'Switch mode','kind':'switch_mode','status':'completed'})
upd({'sessionUpdate':'session_info_update','title':'Spec Session'})
send({'jsonrpc':'2.0','method':'$/custom_notice','params':{'info':'ignored'}})

send({'jsonrpc':'2.0','id':'unk-str-1','method':'custom/unsupported_method','params':{}})
ur = expect_resp(recv(), 'unk-str-1')
assert ur['error']['code'] == -32601

send({'jsonrpc':'2.0','id':'fs-r-1','method':'fs/read_text_file','params':{'sessionId':'spec-s1','path':'/abs/file.txt','line':2,'limit':2}})
rr1 = expect_resp(recv(), 'fs-r-1')
assert rr1['result']['content'] == 'L2\nL3\n'
send({'jsonrpc':'2.0','id':301,'method':'fs/read_text_file','params':{'sessionId':'spec-s1','path':'/abs/missing.txt'}})
rr2 = expect_resp(recv(), 301)
assert rr2['error']['code'] == -32002

send({'jsonrpc':'2.0','id':'fs-w-1','method':'fs/write_text_file','params':{'sessionId':'spec-s1','path':'/abs/file.txt','content':'updated\n'}})
wr1 = expect_resp(recv(), 'fs-w-1')
assert wr1['result'] == {}

send({'jsonrpc':'2.0','id':'term-c-1','method':'terminal/create','params':{'sessionId':'spec-s1','command':'python3','args':['-c','import os,sys; assert os.environ.get("PATH"); assert sys.stdout.isatty(); sys.stdout.write("aa🎉" + os.environ["ACP_ENV_TEST"])'],'env':[{'name':'ACP_ENV_TEST','value':'ENVOK'}],'outputByteLimit':8}})
tcr = expect_resp(recv(), 'term-c-1')
tid1 = tcr['result']['terminalId']
send({'jsonrpc':'2.0','id':'term-w-1','method':'terminal/wait_for_exit','params':{'sessionId':'spec-s1','terminalId':tid1}})
twr = expect_resp(recv(), 'term-w-1')
assert twr['result']['exitCode'] == 0 and twr['result']['signal'] is None
send({'jsonrpc':'2.0','id':'term-o-1','method':'terminal/output','params':{'sessionId':'spec-s1','terminalId':tid1}})
tor = expect_resp(recv(), 'term-o-1')
out1 = tor['result']['output']
assert tor['result']['truncated'] is True
assert '\ufffd' not in out1
assert len(out1.encode('utf-8')) <= 8
assert out1 == 'ENVOK', f'unexpected truncated output: {out1!r}'
assert tor['result']['exitStatus'] == {'exitCode': 0, 'signal': None}
send({'jsonrpc':'2.0','id':'term-r-1','method':'terminal/release','params':{'sessionId':'spec-s1','terminalId':tid1}})
assert expect_resp(recv(), 'term-r-1')['result'] == {}

send({'jsonrpc':'2.0','id':302,'method':'terminal/create','params':{'sessionId':'spec-s1','command':'sleep 30'}})
tid2 = expect_resp(recv(), 302)['result']['terminalId']
send({'jsonrpc':'2.0','id':'term-k-2','method':'terminal/kill','params':{'sessionId':'spec-s1','terminalId':tid2}})
assert expect_resp(recv(), 'term-k-2')['result'] == {}
send({'jsonrpc':'2.0','id':'term-o-2','method':'terminal/output','params':{'sessionId':'spec-s1','terminalId':tid2}})
tor2 = expect_resp(recv(), 'term-o-2')
assert tor2['result']['exitStatus']['signal'] == 'SIGKILL'
send({'jsonrpc':'2.0','id':'term-r-2','method':'terminal/release','params':{'sessionId':'spec-s1','terminalId':tid2}})
assert expect_resp(recv(), 'term-r-2')['result'] == {}

send({'jsonrpc':'2.0','id':'perm-sel-1','method':'session/request_permission','params':{'sessionId':'spec-s1','toolCall':{'toolCallId':'tc-p1','title':'Run tool','kind':'execute'},'options':[{'optionId':'allow_once','name':'Allow once','kind':'allow_once'},{'optionId':'reject_once','name':'Reject','kind':'reject_once'}]}})
pr1 = expect_resp(recv(), 'perm-sel-1')
assert pr1['result'] == {'outcome':{'outcome':'selected','optionId':'allow_once'}}
upd({'sessionUpdate':'agent_message_chunk','content':{'type':'text','text':'ALL_SPEC_OK'}})
send({'jsonrpc':'2.0','id':p1,'result':{'stopReason':'end_turn'}})

p2, _ = expect_req(recv(), 'session/prompt')
send({'jsonrpc':'2.0','id':'perm-c-1','method':'session/request_permission','params':{'sessionId':'spec-s1','toolCall':{'toolCallId':'tc-c1','title':'Op 1','kind':'execute'},'options':[{'optionId':'allow_once','name':'Allow','kind':'allow_once'}]}})
send({'jsonrpc':'2.0','id':402,'method':'session/request_permission','params':{'sessionId':'spec-s1','toolCall':{'toolCallId':'tc-c2','title':'Op 2','kind':'execute'},'options':[{'optionId':'allow_once','name':'Allow','kind':'allow_once'}]}})
pc1 = expect_resp(recv(), 'perm-c-1')
assert pc1['result'] == {'outcome':{'outcome':'cancelled'}}
pc2 = expect_resp(recv(), 402)
assert pc2['result'] == {'outcome':{'outcome':'cancelled'}}
cn = recv()
assert cn['jsonrpc'] == '2.0' and 'id' not in cn and cn['method'] == 'session/cancel' and cn['params']['sessionId'] == 'spec-s1'
send({'jsonrpc':'2.0','id':p2,'result':{'stopReason':'cancelled'}})

for sr in ['max_tokens', 'max_turn_requests', 'refusal']:
  pi, _ = expect_req(recv(), 'session/prompt')
  send({'jsonrpc':'2.0','id':pi,'result':{'stopReason':sr}})
"#;

    let sid = SessionId(501);
    let (handle, mut events) = spawn_session(
        SessionConfig {
            session_id: sid,
            command: "python3".to_owned(),
            args: vec!["-u".to_owned(), "-c".to_owned(), mock_py.to_owned()],
            env: Vec::new(),
            cwd: abs_cwd,
            permission_mode: PermissionMode::Ask,
            initial_prompt: None,
        },
        None,
    );

    let mut ready_ok = false;
    let mut saw_cfg_ok = false;
    let mut saw_mode_ok = false;
    let mut saw_model_ok = false;
    let mut saw_switch_mode_tool = false;
    let mut saw_usage_cost = false;
    let mut saw_msg = String::new();
    let mut stop_reasons = Vec::new();
    let mut pending_cancel_perms = 0usize;

    let run = tokio::time::timeout(Duration::from_secs(20), async {
        while stop_reasons.len() < 5 {
            let Some(ev) = events.recv().await else {
                panic!("event channel closed early");
            };
            match ev {
                WorkerEvent::Ready { init, session, .. } => {
                    assert_eq!(init.agent_name, "StrictSpecAgent");
                    assert_eq!(init.auth_methods, vec!["token_auth"]);
                    assert_eq!(session.remote_session_id, "spec-s1");
                    assert_eq!(session.config_options.len(), 3);
                    ready_ok = true;
                    handle.set_config_option("tier", "pro");
                }
                WorkerEvent::ConfigOptionsUpdated { options, .. } => {
                    assert_eq!(options.len(), 1);
                    assert_eq!(options[0].current_value, "pro");
                    saw_cfg_ok = true;
                    handle.set_config_option("mode", "plan");
                }
                WorkerEvent::Update { update, .. } => match update {
                    SessionUpdate::CurrentMode { mode_id } => {
                        if !saw_mode_ok {
                            assert_eq!(mode_id, "plan");
                            saw_mode_ok = true;
                            handle.set_config_option("model", "m2");
                        }
                    }
                    SessionUpdate::CurrentModel { model_id } => {
                        assert_eq!(model_id, "m2");
                        saw_model_ok = true;
                        handle.send_prompt_text("turn 1");
                    }
                    SessionUpdate::ToolCall(tu) => {
                        if tu.kind == Some(ToolKind::SwitchMode) {
                            saw_switch_mode_tool = true;
                        }
                    }
                    SessionUpdate::Usage(usage) => {
                        if usage.cost_currency.as_deref() == Some("USD") && usage.used == 1024 {
                            saw_usage_cost = true;
                        }
                    }
                    SessionUpdate::AgentMessageChunk { text } => {
                        saw_msg.push_str(&text);
                    }
                    _ => {}
                },
                WorkerEvent::FsReadReq {
                    rpc_id,
                    path,
                    line,
                    limit,
                    ..
                } => {
                    if path == "/abs/file.txt" {
                        let sliced = slice_text_lines("L1\nL2\nL3\nL4\n", line, limit);
                        handle.respond_fs_read(rpc_id, Ok(sliced));
                    } else {
                        handle.respond_fs_read(rpc_id, Err(format!("File not found: {path}")));
                    }
                }
                WorkerEvent::FsWriteReq {
                    rpc_id, content, ..
                } => {
                    assert_eq!(content, "updated\n");
                    handle.respond_fs_write(rpc_id, Ok(()));
                }
                WorkerEvent::PermissionReq { req, .. } => {
                    if req.tool_call_id == "tc-p1" {
                        assert_eq!(req.rpc_id, RequestId::Str("perm-sel-1".to_owned()));
                        handle.respond_permission(req.rpc_id, Some("allow_once".to_owned()));
                    } else {
                        pending_cancel_perms += 1;
                        if pending_cancel_perms == 2 {
                            handle.cancel_turn();
                        }
                    }
                }
                WorkerEvent::TurnDone { stop_reason, .. } => {
                    stop_reasons.push(stop_reason);
                    if stop_reasons.len() < 5 {
                        handle.send_prompt_text(format!("turn {}", stop_reasons.len() + 1));
                    }
                }
                WorkerEvent::SessionError { message, .. } => {
                    panic!("unexpected session error: {message}");
                }
                WorkerEvent::SessionClosed { reason, .. } => {
                    panic!("unexpected early close: {reason}");
                }
                _ => {}
            }
        }
    })
    .await;

    handle.shutdown().await;
    run.expect("test timed out");

    assert!(ready_ok);
    assert!(saw_cfg_ok);
    assert!(saw_mode_ok);
    assert!(saw_model_ok);
    assert!(saw_switch_mode_tool);
    assert!(saw_usage_cost);
    assert_eq!(saw_msg, "ALL_SPEC_OK");
    assert_eq!(
        stop_reasons,
        vec![
            StopReason::EndTurn,
            StopReason::Cancelled,
            StopReason::MaxTokens,
            StopReason::MaxTurnRequests,
            StopReason::Refusal,
        ]
    );
}

#[tokio::test]
async fn rule_22_fatal_init_and_non_looping_auth_failures() {
    let abs_cwd = canonicalize_cwd(Path::new("."));

    let scripts = [
        r#"
import sys, json
m = json.loads(sys.stdin.readline())
sys.stdout.write(json.dumps({'jsonrpc':'2.0','id':m['id'],'result':{'protocolVersion':2,'agentInfo':{'name':'V2','version':'2.0'}}})+'\n')
sys.stdout.flush()
next_line = sys.stdin.readline()
assert next_line == '', f'client must not send session/new on version mismatch, got {next_line!r}'
"#,
        r#"
import sys, json
def send(o): sys.stdout.write(json.dumps(o)+'\n'); sys.stdout.flush()
def recv(): l = sys.stdin.readline(); return json.loads(l) if l else None
m1 = recv(); send({'jsonrpc':'2.0','id':m1['id'],'result':{'protocolVersion':1,'authMethods':[{'id':'tok','name':'Token'}]}})
m2 = recv(); assert m2['method']=='session/new'; send({'jsonrpc':'2.0','id':m2['id'],'error':{'code':-32000,'message':'auth req'}})
m3 = recv(); assert m3['method']=='authenticate' and m3['params']['methodId']=='tok'; send({'jsonrpc':'2.0','id':m3['id'],'error':{'code':-32001,'message':'bad token'}})
"#,
        r#"
import sys, json
def send(o): sys.stdout.write(json.dumps(o)+'\n'); sys.stdout.flush()
def recv(): l = sys.stdin.readline(); return json.loads(l) if l else None
m1 = recv(); send({'jsonrpc':'2.0','id':m1['id'],'result':{'protocolVersion':1,'authMethods':[{'id':'tok','name':'Token'}]}})
m2 = recv(); assert m2['method']=='session/new'; send({'jsonrpc':'2.0','id':m2['id'],'error':{'code':-32000,'message':'auth req 1'}})
m3 = recv(); assert m3['method']=='authenticate'; send({'jsonrpc':'2.0','id':m3['id'],'result':None})
m4 = recv(); assert m4['method']=='session/new'; send({'jsonrpc':'2.0','id':m4['id'],'error':{'code':-32000,'message':'auth req 2'}})
"#,
        r#"
import sys, json
def send(o): sys.stdout.write(json.dumps(o)+'\n'); sys.stdout.flush()
def recv(): l = sys.stdin.readline(); return json.loads(l) if l else None
m1 = recv(); send({'jsonrpc':'2.0','id':m1['id'],'result':{'protocolVersion':1,'authMethods':[{'id':'term_login','name':'Login','type':'terminal'}]}})
m2 = recv(); assert m2['method']=='session/new'; send({'jsonrpc':'2.0','id':m2['id'],'error':{'code':-32000,'message':'terminal auth required'}})
"#,
        r#"
import sys, json
def send(o): sys.stdout.write(json.dumps(o)+'\n'); sys.stdout.flush()
def recv(): l = sys.stdin.readline(); return json.loads(l) if l else None
m1 = recv(); send({'jsonrpc':'2.0','id':m1['id'],'result':{'protocolVersion':1}})
m2 = recv(); assert m2['method']=='session/new'; send({'jsonrpc':'2.0','id':m2['id'],'result':{'sessionId':''}})
"#,
    ];

    for (idx, script) in scripts.iter().enumerate() {
        let (handle, mut events) = spawn_session(
            SessionConfig {
                session_id: SessionId(800 + idx as u64),
                command: "python3".to_owned(),
                args: vec!["-u".to_owned(), "-c".to_owned(), (*script).to_owned()],
                env: Vec::new(),
                cwd: abs_cwd.clone(),
                permission_mode: PermissionMode::Ask,
                initial_prompt: None,
            },
            None,
        );

        let err_msg = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match events.recv().await {
                    Some(WorkerEvent::SessionError { message, .. }) => return message,
                    Some(WorkerEvent::Ready { .. }) => {
                        panic!("scenario {idx} must not become ready");
                    }
                    None => panic!("scenario {idx} closed without SessionError"),
                    _ => {}
                }
            }
        })
        .await
        .expect("scenario timed out");

        handle.shutdown().await;

        if idx == 0 {
            assert!(err_msg.contains("protocol version"));
        }
        if idx == 4 {
            assert!(err_msg.contains("empty sessionId"));
        }
    }
}

struct BufferFirstFsHost {
    buffers: Mutex<HashMap<PathBuf, String>>,
    writes: Mutex<Vec<(PathBuf, FsWriteOutcome)>>,
}

impl AcpFsHost for BufferFirstFsHost {
    fn read_text_file(
        &self,
        path: &Path,
        line: Option<u64>,
        limit: Option<u64>,
    ) -> Result<String, FsHostError> {
        if !path.is_absolute() {
            return Err(FsHostError::InvalidPath(
                "path must be an absolute path".to_owned(),
            ));
        }
        if let Some(live) = self.buffers.lock().unwrap().get(path) {
            return Ok(slice_text_lines(live, line, limit));
        }
        let disk = std::fs::read_to_string(path)
            .map_err(|e| FsHostError::NotFound(format!("missing {}: {e}", path.display())))?;
        Ok(slice_text_lines(&disk, line, limit))
    }

    fn write_text_file(&self, path: &Path, content: &str) -> Result<FsWriteOutcome, FsHostError> {
        let outcome = write_text_file_atomic(path, content)?;
        self.buffers
            .lock()
            .unwrap()
            .insert(path.to_path_buf(), content.to_owned());
        self.writes
            .lock()
            .unwrap()
            .push((path.to_path_buf(), outcome.clone()));
        Ok(outcome)
    }
}

#[tokio::test]
async fn rule_23_fs_host_buffer_first_atomic_write_and_prompt_content_blocks() {
    let base = std::env::temp_dir().join(format!("rim-acp-r23-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();

    let live_path = base.join("live.txt");
    let disk_path = base.join("disk_only.txt");
    let nested_new = base.join("nested/dir/new.txt");

    std::fs::write(&live_path, "disk1\ndisk2\n").unwrap();
    std::fs::write(&disk_path, "d1\nd2\nd3\n").unwrap();

    let mut open_bufs = HashMap::new();
    open_bufs.insert(live_path.clone(), "u1\nu2\nu3\n".to_owned());
    let host = Arc::new(BufferFirstFsHost {
        buffers: Mutex::new(open_bufs),
        writes: Mutex::new(Vec::new()),
    });

    assert!(host.read_text_file(Path::new("relative.txt"), None, None).is_err());
    assert!(host.write_text_file(Path::new("rel_write.txt"), "nope").is_err());

    let mock_py = format!(
        r#"
import sys, json
def send(o): sys.stdout.write(json.dumps(o)+'\n'); sys.stdout.flush()
def recv(): l = sys.stdin.readline(); return json.loads(l) if l else None
m1 = recv(); send({{'jsonrpc':'2.0','id':m1['id'],'result':{{'protocolVersion':1}}}})
m2 = recv(); send({{'jsonrpc':'2.0','id':m2['id'],'result':{{'sessionId':'fs-s1'}}}})
p1 = recv()
blocks = p1['params']['prompt']
assert len(blocks) == 1 and blocks[0]['type'] == 'text'
assert '@live.txt:L1-L2' in blocks[0]['text'] and '@disk_only.txt' in blocks[0]['text']

send({{'jsonrpc':'2.0','id':1,'method':'fs/read_text_file','params':{{'sessionId':'fs-s1','path':{live_p},'line':2,'limit':1}}}})
r1 = recv(); assert r1['result']['content'] == 'u2\n', r1

send({{'jsonrpc':'2.0','id':2,'method':'fs/read_text_file','params':{{'sessionId':'fs-s1','path':{disk_p},'line':2,'limit':2}}}})
r2 = recv(); assert r2['result']['content'] == 'd2\nd3\n', r2

send({{'jsonrpc':'2.0','id':3,'method':'fs/write_text_file','params':{{'sessionId':'fs-s1','path':{new_p},'content':'hello\n'}}}})
r3 = recv(); assert r3['result'] == {{}}, r3

send({{'jsonrpc':'2.0','id':p1['id'],'result':{{'stopReason':'end_turn'}}}})
"#,
        live_p = serde_json::to_string(&live_path.to_string_lossy()).unwrap(),
        disk_p = serde_json::to_string(&disk_path.to_string_lossy()).unwrap(),
        new_p = serde_json::to_string(&nested_new.to_string_lossy()).unwrap(),
    );

    let prompt_blocks = vec![ContentBlock::text(
        "@live.txt:L1-L2\nExplain @disk_only.txt please",
    )];
    let (handle, mut events) = spawn_session(
        SessionConfig {
            session_id: SessionId(901),
            command: "python3".to_owned(),
            args: vec!["-u".to_owned(), "-c".to_owned(), mock_py],
            env: Vec::new(),
            cwd: base.clone(),
            permission_mode: PermissionMode::Ask,
            initial_prompt: Some(prompt_blocks),
        },
        Some(host.clone()),
    );

    let done = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await {
                Some(WorkerEvent::TurnDone { stop_reason, .. }) => return stop_reason,
                Some(WorkerEvent::SessionError { message, .. }) => panic!("{message}"),
                Some(WorkerEvent::SessionClosed { reason, .. }) => panic!("closed: {reason}"),
                None => panic!("channel closed"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out");

    handle.shutdown().await;
    assert_eq!(done, StopReason::EndTurn);
    assert_eq!(std::fs::read_to_string(&nested_new).unwrap(), "hello\n");
    let writes = host.writes.lock().unwrap();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].0, nested_new);
    assert!(writes[0].1.created_file);
    assert_eq!(writes[0].1.baseline, None);

    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn rule_24_and_25_adversarial_stdio_e2e_large_frames_pty_drain_release_and_cancel_race() {
    let mock_py = r#"
import sys, json
def send(o): sys.stdout.write(json.dumps(o)+'\n'); sys.stdout.flush()
def recv(): l = sys.stdin.readline(); return json.loads(l) if l else None
def expect_req(m, meth):
  assert m is not None and m.get('jsonrpc') == '2.0' and m.get('method') == meth, f'expected {meth}, got {m}'
  return m['id'], m.get('params', {})
def expect_resp(m, expected_id):
  assert m is not None and m.get('jsonrpc') == '2.0' and 'method' not in m, f'bad resp {m}'
  assert type(m.get('id')) is type(expected_id) and m.get('id') == expected_id, f'id mismatch {m} vs {expected_id!r}'
  return m

iid, _ = expect_req(recv(), 'initialize')
send({'jsonrpc':'2.0','id':iid,'result':{'protocolVersion':1}})
sn, snp = expect_req(recv(), 'session/new')
assert snp['cwd'].startswith('/'), f'cwd not absolute: {snp}'
send({'jsonrpc':'2.0','id':sn,'result':{'sessionId':'adv-s1'}})

p1, _ = expect_req(recv(), 'session/prompt')

send({'jsonrpc':'2.0','id':0,'method':'fs/read_text_file','params':{'sessionId':'adv-s1','path':'rel.txt'}})
assert expect_resp(recv(), 0)['error']['code'] == -32602
send({'jsonrpc':'2.0','id':-7,'method':'fs/read_text_file','params':{'sessionId':'adv-s1','path':'/abs/x','line':0}})
assert expect_resp(recv(), -7)['error']['code'] == -32602
esc_id = 'esc"id\\ok'
send({'jsonrpc':'2.0','id':esc_id,'method':'fs/read_text_file','params':{'sessionId':'adv-s1','path':'/abs/x','limit':-1}})
assert expect_resp(recv(), esc_id)['error']['code'] == -32602
send({'jsonrpc':'2.0','id':11,'method':'fs/write_text_file','params':{'sessionId':'adv-s1','path':'rel.txt','content':'x'}})
assert expect_resp(recv(), 11)['error']['code'] == -32602
send({'jsonrpc':'2.0','id':12,'method':'terminal/create','params':{'sessionId':'adv-s1','command':'echo','cwd':'rel/dir'}})
assert expect_resp(recv(), 12)['error']['code'] == -32602
send({'jsonrpc':'2.0','id':13,'method':'terminal/create','params':{'sessionId':'adv-s1','command':'echo','outputByteLimit':-5}})
assert expect_resp(recv(), 13)['error']['code'] == -32602

for mid, meth in [(20,'terminal/output'),(21,'terminal/wait_for_exit'),(22,'terminal/kill'),(23,'terminal/release')]:
  send({'jsonrpc':'2.0','id':mid,'method':meth,'params':{'sessionId':'adv-s1','terminalId':'no-such-term'}})
  assert expect_resp(recv(), mid)['error']['code'] == -32002, f'{meth} did not return -32002'

big_chunk = 'X' * 210000
send({'jsonrpc':'2.0','method':'session/update','params':{'sessionId':'adv-s1','update':{'sessionUpdate':'agent_message_chunk','content':{'type':'text','text':big_chunk}}}})
send({'jsonrpc':'2.0','id':30,'method':'fs/read_text_file','params':{'sessionId':'adv-s1','path':'/abs/big.txt'}})
br = expect_resp(recv(), 30)
assert len(br['result']['content']) == 210000

send({'jsonrpc':'2.0','id':40,'method':'terminal/create','params':{'sessionId':'adv-s1','command':'python3','args':['-c','import os,sys,time; sys.stdout.write(os.getcwd()); sys.stdout.flush(); time.sleep(0.25)'],'cwd':'/tmp'}})
tid_run = expect_resp(recv(), 40)['result']['terminalId']
send({'jsonrpc':'2.0','id':400,'method':'terminal/output','params':{'sessionId':'wrong-session','terminalId':tid_run}})
assert expect_resp(recv(), 400)['error']['code'] == -32002
send({'jsonrpc':'2.0','id':41,'method':'terminal/output','params':{'sessionId':'adv-s1','terminalId':tid_run}})
r_run = expect_resp(recv(), 41)['result']
assert r_run.get('exitStatus') is None
send({'jsonrpc':'2.0','id':42,'method':'terminal/wait_for_exit','params':{'sessionId':'adv-s1','terminalId':tid_run}})
assert expect_resp(recv(), 42)['result'] == {'exitCode': 0, 'signal': None}
send({'jsonrpc':'2.0','id':43,'method':'terminal/output','params':{'sessionId':'adv-s1','terminalId':tid_run}})
r_fin = expect_resp(recv(), 43)['result']
assert r_fin['output'] == '/tmp' and r_fin['truncated'] is False and r_fin['exitStatus'] == {'exitCode': 0, 'signal': None}

send({'jsonrpc':'2.0','id':44,'method':'terminal/kill','params':{'sessionId':'adv-s1','terminalId':tid_run}})
assert expect_resp(recv(), 44)['result'] == {}
send({'jsonrpc':'2.0','id':45,'method':'terminal/output','params':{'sessionId':'adv-s1','terminalId':tid_run}})
assert expect_resp(recv(), 45)['result']['exitStatus'] == {'exitCode': 0, 'signal': None}
send({'jsonrpc':'2.0','id':46,'method':'terminal/release','params':{'sessionId':'adv-s1','terminalId':tid_run}})
assert expect_resp(recv(), 46)['result'] == {}
send({'jsonrpc':'2.0','id':47,'method':'terminal/output','params':{'sessionId':'adv-s1','terminalId':tid_run}})
assert expect_resp(recv(), 47)['error']['code'] == -32002

send({'jsonrpc':'2.0','id':48,'method':'terminal/create','params':{'sessionId':'adv-s1','command':'sleep 30'}})
tid_rel = expect_resp(recv(), 48)['result']['terminalId']
send({'jsonrpc':'2.0','id':'wait-rel','method':'terminal/wait_for_exit','params':{'sessionId':'adv-s1','terminalId':tid_rel}})
send({'jsonrpc':'2.0','id':'do-rel','method':'terminal/release','params':{'sessionId':'adv-s1','terminalId':tid_rel}})
got_pair = {}
for _ in range(2):
  r = recv()
  got_pair[r['id']] = r['result']
assert got_pair['do-rel'] == {}
assert got_pair['wait-rel'] == {'exitCode': None, 'signal': 'SIGKILL'}

send({'jsonrpc':'2.0','id':50,'method':'terminal/create','params':{'sessionId':'adv-s1','command':'python3','args':['-c','import sys; sys.stdout.write("Z" * 140000); sys.stdout.flush()'],'outputByteLimit':200000}})
tid_big = expect_resp(recv(), 50)['result']['terminalId']
send({'jsonrpc':'2.0','id':51,'method':'terminal/wait_for_exit','params':{'sessionId':'adv-s1','terminalId':tid_big}})
assert expect_resp(recv(), 51)['result']['exitCode'] == 0
send({'jsonrpc':'2.0','id':52,'method':'terminal/output','params':{'sessionId':'adv-s1','terminalId':tid_big}})
r_big = expect_resp(recv(), 52)['result']
assert r_big['truncated'] is False and len(r_big['output']) == 140000, f'got len {len(r_big["output"])}'
send({'jsonrpc':'2.0','id':53,'method':'terminal/release','params':{'sessionId':'adv-s1','terminalId':tid_big}})
assert expect_resp(recv(), 53)['result'] == {}
send({'jsonrpc':'2.0','id':p1,'result':{'stopReason':'end_turn'}})

p2, _ = expect_req(recv(), 'session/prompt')
send({'jsonrpc':'2.0','id':60,'method':'session/request_permission','params':{'sessionId':'adv-s1','toolCall':{'toolCallId':'tc-r1','title':'Wait','kind':'execute'},'options':[{'optionId':'allow','name':'Allow','kind':'allow_once'}]}})
assert expect_resp(recv(), 60)['result'] == {'outcome':{'outcome':'cancelled'}}
cn = recv()
assert cn['method'] == 'session/cancel' and 'id' not in cn
send({'jsonrpc':'2.0','id':61,'method':'session/request_permission','params':{'sessionId':'adv-s1','toolCall':{'toolCallId':'tc-r2','title':'Late','kind':'execute'},'options':[{'optionId':'allow','name':'Allow','kind':'allow_once'}]}})
assert expect_resp(recv(), 61)['result'] == {'outcome':{'outcome':'cancelled'}}
send({'jsonrpc':'2.0','id':p2,'error':{'code':-32800,'message':'Request cancelled','data':{'reason':'user'}}})

p3, _ = expect_req(recv(), 'session/prompt')
send({'jsonrpc':'2.0','id':p3,'result':{'stopReason':'end_turn'}})
"#;

    let big_payload = "0123456789".repeat(21_000);
    let (handle, mut events) = spawn_session(
        SessionConfig {
            session_id: SessionId(950),
            command: "python3".to_owned(),
            args: vec!["-u".to_owned(), "-c".to_owned(), mock_py.to_owned()],
            env: Vec::new(),
            cwd: PathBuf::from("."),
            permission_mode: PermissionMode::Ask,
            initial_prompt: Some(vec![ContentBlock::text("turn 1")]),
        },
        None,
    );

    let mut big_msg_len = 0usize;
    let mut done_cnt = 0usize;
    let mut turn_err_cnt = 0usize;

    let run = tokio::time::timeout(Duration::from_secs(20), async {
        while done_cnt < 2 {
            let Some(ev) = events.recv().await else {
                panic!("closed early");
            };
            match ev {
                WorkerEvent::Update {
                    update: SessionUpdate::AgentMessageChunk { text },
                    ..
                } => {
                    big_msg_len += text.len();
                }
                WorkerEvent::FsReadReq { rpc_id, path, .. } => {
                    assert_eq!(path, "/abs/big.txt");
                    handle.respond_fs_read(rpc_id, Ok(big_payload.clone()));
                }
                WorkerEvent::PermissionReq { req, .. } => {
                    assert_eq!(req.tool_call_id, "tc-r1");
                    handle.cancel_turn();
                }
                WorkerEvent::TurnDone { stop_reason, .. } => {
                    assert_eq!(stop_reason, StopReason::EndTurn);
                    done_cnt += 1;
                    if done_cnt == 1 {
                        handle.send_prompt_text("turn 2");
                    }
                }
                WorkerEvent::TurnError { code, message, .. } => {
                    assert_eq!(code, ERR_REQUEST_CANCELLED);
                    assert_eq!(message, "Request cancelled");
                    turn_err_cnt += 1;
                    handle.send_prompt_text("turn 3");
                }
                WorkerEvent::SessionError { message, .. } => {
                    panic!("unexpected session error: {message}");
                }
                WorkerEvent::SessionClosed { reason, .. } => {
                    panic!("unexpected session close: {reason}");
                }
                _ => {}
            }
        }
    })
    .await;

    handle.shutdown().await;
    run.expect("adversarial test timed out");

    assert_eq!(big_msg_len, 210_000);
    assert_eq!(turn_err_cnt, 1);
    assert_eq!(done_cnt, 2);
}

#[tokio::test]
async fn probe_agent_handshake_and_error_paths() {
    let ok_py = r#"
import sys, json
m = json.loads(sys.stdin.readline())
sys.stdout.write(json.dumps({'jsonrpc':'2.0','id':m['id'],'result':{'protocolVersion':1,'agentInfo':{'name':'ProbeBot','version':'3.2.1'},'agentCapabilities':{'loadSession':True,'promptCapabilities':{'embeddedContext':True}}}}) + '\n')
sys.stdout.flush()
"#;
    let ok_args = vec!["-u".to_owned(), "-c".to_owned(), ok_py.to_owned()];
    let res = probe_agent("python3", &ok_args, &[], None, Duration::from_secs(5))
        .await
        .expect("probe ok");
    assert_eq!(res.init.agent_name, "ProbeBot");
    assert_eq!(res.init.agent_version, "3.2.1");
    assert!(res.init.supports_load_session);
    assert!(res.init.supports_embedded_context);
    assert!(res.summary.contains("ProbeBot 3.2.1"));
    assert!(res.summary.contains("ACP v1"));

    let bad_ver_py = r#"
import sys, json
m = json.loads(sys.stdin.readline())
sys.stdout.write(json.dumps({'jsonrpc':'2.0','id':m['id'],'result':{'protocolVersion':9}}) + '\n')
sys.stdout.flush()
"#;
    let err = probe_agent(
        "python3",
        &["-u".to_owned(), "-c".to_owned(), bad_ver_py.to_owned()],
        &[],
        None,
        Duration::from_secs(5),
    )
    .await
    .unwrap_err();
    assert_eq!(err, ProbeError::UnsupportedProtocol(9));

    let err_exit_py = "import sys; sys.stderr.write('boom stderr\\n'); sys.exit(2)";
    let err = probe_agent(
        "python3",
        &["-u".to_owned(), "-c".to_owned(), err_exit_py.to_owned()],
        &[],
        None,
        Duration::from_secs(5),
    )
    .await
    .unwrap_err();
    assert_eq!(err, ProbeError::ExitedEarly("boom stderr".to_owned()));

    let slow_py = "import time; time.sleep(5)";
    let err = probe_agent(
        "python3",
        &["-u".to_owned(), "-c".to_owned(), slow_py.to_owned()],
        &[],
        None,
        Duration::from_millis(150),
    )
    .await
    .unwrap_err();
    assert_eq!(err, ProbeError::Timeout);
}

#[tokio::test]
#[ignore]
async fn live_agy_acp_initialize_and_session_new_smoke() {
    let agy = "/home/xonecas/.local/bin/agy";
    let cwd = canonicalize_cwd(Path::new("."));

    let probe = probe_agent(
        agy,
        &["acp".to_owned()],
        &[],
        Some(&cwd),
        Duration::from_secs(15),
    )
    .await
    .expect("agy acp probe failed");
    assert_eq!(probe.init.protocol_version, 1);

    let (handle, mut events) = spawn_session(
        SessionConfig {
            session_id: SessionId(1),
            command: agy.to_owned(),
            args: vec!["acp".to_owned()],
            env: Vec::new(),
            cwd,
            permission_mode: PermissionMode::Ask,
            initial_prompt: None,
        },
        None,
    );

    let (init, session) = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            match events.recv().await {
                Some(WorkerEvent::Ready { init, session, .. }) => return (init, session),
                Some(WorkerEvent::SessionError { message, .. }) => {
                    panic!("agy session error: {message}")
                }
                Some(WorkerEvent::SessionClosed { reason, .. }) => {
                    panic!("agy session closed: {reason}")
                }
                None => panic!("agy event channel closed"),
                _ => {}
            }
        }
    })
    .await
    .expect("agy session/new timed out");

    handle.shutdown().await;
    assert_eq!(init.protocol_version, 1);
    assert!(!session.remote_session_id.is_empty());
    println!(
        "agy probe: {} | session_id={} | config_options={}",
        probe.summary,
        session.remote_session_id,
        session.config_options.len()
    );
}
