pub mod approvals;
pub mod attachments;
pub mod bots;
pub mod cli_environment;
pub mod cli_sessions;
pub mod connectors;
pub mod conversations;
pub mod devices;
pub mod dictation;
pub mod external_bots;
pub mod feishu;
pub mod finance;
pub mod groups;
pub mod identity;
pub mod jobs;
pub mod library;
pub mod memory;
pub mod models;
pub mod routines;
pub mod runtime;
pub mod sync_push;
pub mod teams;
pub mod todos;
pub mod vault;
pub mod wecom;

pub const REGISTRY: &[&[crate::http::Route]] = &[
    identity::ROUTES,
    sync_push::ROUTES,
    devices::ROUTES,
    dictation::ROUTES,
    bots::ROUTES,
    conversations::ROUTES,
    runtime::ROUTES,
    approvals::ROUTES,
    todos::ROUTES,
    routines::ROUTES,
    jobs::ROUTES,
    groups::ROUTES,
    attachments::ROUTES,
    models::ROUTES,
    vault::ROUTES,
    connectors::ROUTES,
    feishu::ROUTES,
    wecom::ROUTES,
    finance::ROUTES,
    external_bots::ROUTES,
    teams::ROUTES,
    cli_environment::ROUTES,
    cli_sessions::ROUTES,
    library::ROUTES,
    memory::ROUTES,
];
