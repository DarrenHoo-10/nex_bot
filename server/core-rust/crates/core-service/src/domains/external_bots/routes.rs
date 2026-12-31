use super::*;
use axum::routing::{get, patch, post, put};
pub const ROUTES: &[Route] = &[
    Route::new("/api/ext/v1/pair", Timeout::Long, || post(handle)).write(),
    Route::new("/api/ext/v1/signal", Timeout::Long, || get(handle)).authenticate_only(),
    Route::new("/api/ext/v1/me", Timeout::Long, || {
        get(handle).patch(handle)
    })
    .authenticate_only(),
    Route::new("/api/ext/v1/wake", Timeout::Long, || put(handle)).write(),
    Route::new("/api/ext/v1/wake/signing-secret", Timeout::Long, || {
        post(handle)
    })
    .write(),
    Route::new("/api/ext/v1/device/link", Timeout::Long, || post(handle)).write(),
    Route::new("/api/ext/v1/checkin", Timeout::Long, || put(handle)).write(),
    Route::new("/api/ext/v1/inbox", Timeout::Long, || get(handle)).authenticate_only(),
    Route::new("/api/ext/v1/chats/{id}/messages", Timeout::Long, || {
        get(handle).post(handle)
    })
    .write(),
    Route::new("/api/ext/v1/attachments", Timeout::Long, || post(handle)).write(),
    Route::new("/api/ext/v1/attachments/{id}", Timeout::Long, || {
        get(handle)
    })
    .authenticate_only(),
    Route::new("/api/ext/v1/attachments/{id}/read", Timeout::Long, || {
        get(handle)
    })
    .authenticate_only(),
    Route::new("/api/ext/v1/groups/{id}/board", Timeout::Long, || {
        get(handle).post(handle)
    })
    .write(),
    Route::new("/api/ext/v1/groups/{id}/work", Timeout::Long, || {
        post(handle)
    })
    .write(),
    Route::new("/api/ext/v1/groups/{id}/files", Timeout::Long, || {
        post(handle)
    })
    .write(),
    Route::new(
        "/api/ext/v1/groups/{id}/files/{file}",
        Timeout::Long,
        || get(handle),
    )
    .authenticate_only(),
    Route::new(
        "/api/ext/v1/groups/{id}/files/{file}/read",
        Timeout::Long,
        || get(handle),
    )
    .authenticate_only(),
    Route::new("/api/ext/v1/mcp", Timeout::Long, || post(handle)).authenticate_only(),
    Route::new("/api/ext/v1/bots", Timeout::Long, || get(handle)).authenticate_only(),
    Route::new("/api/ext/v1/bots/{id}/message", Timeout::Long, || {
        post(handle)
    })
    .write(),
    Route::new("/api/ext/v1/tasks/{id}", Timeout::Long, || get(handle)).authenticate_only(),
    Route::new("/api/ext/v1/groups", Timeout::Long, || get(handle)).authenticate_only(),
    Route::new("/api/ext/v1/memory/recall", Timeout::Long, || get(handle)).authenticate_only(),
    Route::new("/api/ext/v1/memory", Timeout::Long, || {
        get(handle).post(handle)
    })
    .authenticate_only(),
    Route::new("/api/ext/v1/memory/{id}", Timeout::Long, || {
        get(handle).patch(handle)
    })
    .authenticate_only(),
    Route::new("/api/ext/v1/kb/books", Timeout::Long, || {
        get(handle).post(handle)
    })
    .authenticate_only(),
    Route::new("/api/ext/v1/kb/books/{book}/toc", Timeout::Long, || {
        get(handle)
    })
    .authenticate_only(),
    Route::new("/api/ext/v1/kb/books/{book}/pages", Timeout::Long, || {
        post(handle)
    })
    .write(),
    Route::new(
        "/api/ext/v1/kb/books/{book}/pages/{page}",
        Timeout::Long,
        || get(handle).patch(handle),
    )
    .authenticate_only(),
    Route::new("/api/ext/v1/kb/search", Timeout::Long, || get(handle)).authenticate_only(),
    Route::new("/api/ext/v1/todos", Timeout::Long, || {
        get(handle).post(handle)
    })
    .authenticate_only(),
    Route::new("/api/ext/v1/todos/{id}", Timeout::Long, || {
        get(handle).patch(handle)
    })
    .authenticate_only(),
    Route::new("/api/ext/v1/devices", Timeout::Long, || get(handle)).authenticate_only(),
    Route::new("/api/ext/v1/cli/sessions", Timeout::Long, || get(handle)).authenticate_only(),
    Route::new("/api/ext/v1/cli/sessions/start", Timeout::Long, || {
        post(handle)
    })
    .write(),
    Route::new("/api/ext/v1/cli/sessions/{id}", Timeout::Long, || {
        get(handle)
    })
    .authenticate_only(),
    Route::new("/api/ext/v1/cli/sessions/{id}/send", Timeout::Long, || {
        post(handle)
    })
    .write(),
    Route::new(
        "/api/ext/v1/cli/sessions/{id}/interrupt",
        Timeout::Long,
        || post(handle),
    )
    .write(),
    Route::new("/api/ext/v1/secrets", Timeout::Long, || get(handle)).authenticate_only(),
    Route::new("/api/ext/v1/secrets/request", Timeout::Long, || {
        post(handle)
    })
    .write(),
    Route::new("/api/ext/v1/secrets/{id}/reveal", Timeout::Long, || {
        post(handle)
    })
    .write(),
    Route::new("/api/ext/v1/secrets/{id}", Timeout::Long, || {
        patch(handle).delete(handle)
    })
    .write(),
    Route::new("/api/ext/v1/web/fetch", Timeout::Long, || post(handle)).write(),
    Route::new("/api/external-bots/pair/start", Timeout::Long, || {
        post(handle).put(handle).patch(handle).delete(handle)
    })
    .write(),
    Route::new("/api/external-bots/pair/status", Timeout::Long, || {
        get(handle)
    })
    .authenticate_only(),
    Route::new("/api/external-bots/wake", Timeout::Long, || {
        post(handle).put(handle).patch(handle).delete(handle)
    })
    .write(),
    Route::new("/api/external-bots/sleep", Timeout::Long, || {
        post(handle).put(handle).patch(handle).delete(handle)
    })
    .write(),
    Route::new("/api/external-bots/remove", Timeout::Long, || {
        post(handle).put(handle).patch(handle).delete(handle)
    })
    .write(),
];
pub(super) fn operation(path: &str, verb: &str) -> Result<Op> {
    Ok(match (path, verb) {
        ("/api/ext/v1/pair", "POST") => Op::Pair,
        ("/api/ext/v1/signal", "GET") => Op::Signal,
        ("/api/ext/v1/me", "GET") => Op::Me,
        ("/api/ext/v1/me", "PATCH") => Op::UpdateMe,
        ("/api/ext/v1/wake", "PUT") => Op::SetWake,
        ("/api/ext/v1/wake/signing-secret", "POST") => Op::Rotate,
        ("/api/ext/v1/device/link", "POST") => Op::Link,
        ("/api/ext/v1/checkin", "PUT") => Op::Checkin,
        ("/api/ext/v1/inbox", "GET") => Op::Inbox,
        ("/api/ext/v1/chats/{id}/messages", "GET") => Op::ReadChat,
        ("/api/ext/v1/chats/{id}/messages", "POST") => Op::SendChat,
        ("/api/ext/v1/attachments", "POST") => Op::Upload,
        ("/api/ext/v1/attachments/{id}", "GET") => Op::Download,
        ("/api/ext/v1/attachments/{id}/read", "GET") => Op::ReadFile,
        ("/api/ext/v1/groups/{id}/board", "GET") => Op::GroupBoardRead,
        ("/api/ext/v1/groups/{id}/board", "POST") => Op::GroupBoardWrite,
        ("/api/ext/v1/groups/{id}/work", "POST") => Op::GroupWork,
        ("/api/ext/v1/groups/{id}/files", "POST") => Op::GroupUpload,
        ("/api/ext/v1/groups/{id}/files/{file}", "GET") => Op::GroupDownload,
        ("/api/ext/v1/groups/{id}/files/{file}/read", "GET") => Op::GroupRead,
        ("/api/ext/v1/mcp", "POST") => Op::Mcp,
        ("/api/ext/v1/bots", "GET") => Op::Bots,
        ("/api/ext/v1/bots/{id}/message", "POST") => Op::Peer,
        ("/api/ext/v1/tasks/{id}", "GET") => Op::Task,
        ("/api/ext/v1/groups", "GET") => Op::Groups,
        ("/api/ext/v1/memory/recall", "GET") => Op::Recall,
        ("/api/ext/v1/memory", "GET") => Op::Memories,
        ("/api/ext/v1/memory", "POST") => Op::NewMemory,
        ("/api/ext/v1/memory/{id}", "GET") => Op::Memory,
        ("/api/ext/v1/memory/{id}", "PATCH") => Op::EditMemory,
        ("/api/ext/v1/kb/books", "GET") => Op::Books,
        ("/api/ext/v1/kb/books", "POST") => Op::NewBook,
        ("/api/ext/v1/kb/books/{book}/toc", "GET") => Op::Toc,
        ("/api/ext/v1/kb/books/{book}/pages", "POST") => Op::NewPage,
        ("/api/ext/v1/kb/books/{book}/pages/{page}", "GET") => Op::Page,
        ("/api/ext/v1/kb/books/{book}/pages/{page}", "PATCH") => Op::EditPage,
        ("/api/ext/v1/kb/search", "GET") => Op::Search,
        ("/api/ext/v1/todos", "GET") => Op::Todos,
        ("/api/ext/v1/todos", "POST") => Op::NewTodo,
        ("/api/ext/v1/todos/{id}", "GET") => Op::Todo,
        ("/api/ext/v1/todos/{id}", "PATCH") => Op::EditTodo,
        ("/api/ext/v1/devices", "GET") => Op::Devices,
        ("/api/ext/v1/cli/sessions", "GET") => Op::Sessions,
        ("/api/ext/v1/cli/sessions/start", "POST") => Op::Start,
        ("/api/ext/v1/cli/sessions/{id}", "GET") => Op::Session,
        ("/api/ext/v1/cli/sessions/{id}/send", "POST") => Op::SendCli,
        ("/api/ext/v1/cli/sessions/{id}/interrupt", "POST") => Op::Interrupt,
        ("/api/ext/v1/secrets", "GET") => Op::Secrets,
        ("/api/ext/v1/secrets/request", "POST") => Op::RequestSecret,
        ("/api/ext/v1/secrets/{id}/reveal", "POST") => Op::Reveal,
        ("/api/ext/v1/secrets/{id}", "PATCH") => Op::Rename,
        ("/api/ext/v1/secrets/{id}", "DELETE") => Op::DeleteSecret,
        ("/api/ext/v1/web/fetch", "POST") => Op::Fetch,
        ("/api/external-bots/pair/start", "POST" | "PUT" | "PATCH" | "DELETE") => Op::PairStart,
        ("/api/external-bots/pair/status", "GET") => Op::PairStatus,
        ("/api/external-bots/wake", "POST" | "PUT" | "PATCH" | "DELETE") => Op::Wake,
        ("/api/external-bots/sleep", "POST" | "PUT" | "PATCH" | "DELETE") => Op::Sleep,
        ("/api/external-bots/remove", "POST" | "PUT" | "PATCH" | "DELETE") => Op::Remove,
        _ => return Err(CoreError::NotFound),
    })
}
