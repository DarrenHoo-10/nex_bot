use super::*;
use Op::*;
pub struct Request {
    pub op: Op,
    pub object: String,
    pub sub: String,
    pub data: Value,
}
pub enum Rpc {
    Immediate(Option<Value>),
    Call(Request),
}
pub fn request(v: &Value) -> Result<Rpc> {
    let id = &v["id"];
    let params = &v["params"];
    let result =
        |result: Value| Rpc::Immediate(Some(json!({"jsonrpc":"2.0","id":id,"result":result})));
    let method = v["method"].as_str().unwrap_or("");
    if !v.is_object() {
        return Ok(Rpc::Immediate(Some(
            json!({"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"Invalid JSON-RPC request"}}),
        )));
    }
    Ok(match method {
        "notifications/initialized" | "notifications/cancelled" => Rpc::Immediate(None),
        "ping" => result(json!({})),
        "initialize" => {
            let version = params["protocolVersion"]
                .as_str()
                .filter(|s| {
                    matches!(
                        *s,
                        "2025-11-25" | "2025-06-18" | "2025-03-26" | "2024-11-05"
                    )
                })
                .unwrap_or("2025-06-18");
            result(
                json!({"protocolVersion":version,"capabilities":{"tools":{}},"serverInfo":{"name":"nexbot-ecosystem","version":"1.0.0"}}),
            )
        }
        "tools/list" => result(
            json!({"tools":serde_json::from_str::<Value>(include_str!("tools.json")).map_err(|_|CoreError::Internal)?}),
        ),
        "tools/call" => {
            let mut data = if params["arguments"].is_object() {
                params["arguments"].clone()
            } else {
                json!({})
            };
            let mut op = match params["name"].as_str().unwrap_or("") {
                "nex_inbox" => Inbox,
                "nex_chat_read" => ReadChat,
                "nex_chat_send" => SendChat,
                "nex_attachment_read" => ReadFile,
                "nex_attachment_upload" => Upload,
                "nex_bots_list" => Bots,
                "nex_bot_message" => Peer,
                "nex_task_status" => Task,
                "nex_groups_list" => Groups,
                "nex_group_board_read" => GroupBoardRead,
                "nex_group_board_write" => GroupBoardWrite,
                name @ ("nex_group_work_search"
                | "nex_group_work_create"
                | "nex_group_work_attach"
                | "nex_group_work_update") => {
                    // Only the selected tool can choose the operation.
                    data["action"] = json!(name.trim_start_matches("nex_group_work_"));
                    GroupWork
                }
                "nex_find" => Find,
                "nex_memory_save" => SaveMemory,
                "nex_memory_recall" => Recall,
                "nex_memory_list" => Memories,
                "nex_memory_get" => Memory,
                "nex_memory_create" => NewMemory,
                "nex_memory_update" => EditMemory,
                "nex_kb_books" => Books,
                "nex_kb_toc" => Toc,
                "nex_kb_read" => Page,
                "nex_kb_search" => Search,
                "nex_kb_create_book" => NewBook,
                "nex_kb_write_page" => NewPage,
                "nex_todos_list" => Todos,
                "nex_todo_save" => NewTodo,
                "nex_devices_list" => Devices,
                "nex_device_wake" => DeviceWake,
                "nex_cli_sessions" => Sessions,
                "nex_cli_read" => Session,
                "nex_cli_start" => Start,
                "nex_cli_send" => SendCli,
                "nex_secret_list" => Secrets,
                "nex_secret_request" => RequestSecret,
                "nex_secret_reveal" => Reveal,
                "nex_secret_rename" => Rename,
                "nex_secret_delete" => DeleteSecret,
                "nex_web_fetch" => Fetch,
                _ => return Err(error(404, "未知工具")),
            };
            let mut sub = String::new();
            let mut object = String::new();
            match op {
                ReadChat | SendChat => object = text(&data["chatId"], 200)?.into(),
                GroupBoardRead | GroupBoardWrite | GroupWork => {
                    object = text(&data["groupId"], 100)?.into()
                }
                Upload | ReadFile => {
                    let group = data["groupId"].as_str().unwrap_or("").trim();
                    if !group.is_empty() {
                        object = text(&data["groupId"], 100)?.into();
                        op = if op == Upload { GroupUpload } else { GroupRead };
                    }
                    if matches!(op, ReadFile | GroupRead) {
                        let file = if op == ReadFile {
                            "attachmentId"
                        } else {
                            "fileId"
                        };
                        let alt = if op == ReadFile {
                            "fileId"
                        } else {
                            "attachmentId"
                        };
                        let f = text(
                            data.get(file)
                                .filter(|v| !v.is_null())
                                .unwrap_or(&data[alt]),
                            100,
                        )?;
                        if op == ReadFile {
                            object = f.into()
                        } else {
                            sub = f.into()
                        }
                    }
                }
                Peer => object = text(&data["botId"], 100)?.into(),
                Task => object = text(&data["taskId"], 100)?.into(),
                Memory | EditMemory => object = memory_id(text(&data["id"], 100)?)?.into(),
                Toc | Page | NewPage => {
                    object = text(&data["book"], 200)?.into();
                    sub = data["page"].as_str().unwrap_or("").into();
                    if op == NewPage && !sub.trim().is_empty() {
                        op = EditPage
                    }
                }
                NewTodo if data["id"].as_str().is_some_and(|s| !s.trim().is_empty()) => {
                    object = text(&data["id"], 100)?.into();
                    op = EditTodo
                }
                SaveMemory => {
                    if let Some(id) = ["id", "ref"]
                        .iter()
                        .find_map(|k| data[*k].as_str().map(str::trim).filter(|s| !s.is_empty()))
                    {
                        object = memory_id(id)?.to_owned();
                        op = EditMemory;
                    } else if data["supersede"] == true || data.get("expectedVersion").is_some() {
                        return Err(invalid(
                            "supersede 和 expectedVersion 仅用于修改已有记忆，请传入 id",
                        ));
                    }
                }
                DeviceWake => object = text(&data["deviceId"], 100)?.into(),
                Session | SendCli => object = text(&data["key"], 300)?.into(),
                Reveal | Rename | DeleteSecret => object = text(&data["secretId"], 100)?.into(),
                _ => {}
            }
            Rpc::Call(Request {
                op,
                object,
                sub,
                data,
            })
        }
        _ => Rpc::Immediate(Some(
            json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":format!("Method not found: {method}")}}),
        )),
    })
}
pub fn reply(v: &Value, outcome: Result<Value>) -> Value {
    let result = match outcome {
        Ok(x) if v["params"]["name"] == "nex_attachment_read" && x["isImage"] == true => {
            let meta = json!({"id":x["id"],"name":x["name"],"mime":x["mime"],"size":x["size"]});
            json!({"content":[{"type":"text","text":meta.to_string()},{"type":"image","data":x["dataBase64"],"mimeType":x["mime"]}]})
        }
        Ok(x) => json!({"content":[{"type":"text","text":format!("{x:#}")}]}),
        Err(e) => json!({"isError":true,"content":[{"type":"text","text":e.public().message}]}),
    };
    json!({"jsonrpc":"2.0","id":v["id"],"result":result})
}
