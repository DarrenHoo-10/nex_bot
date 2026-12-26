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

// One registration file per domain, independent of its HTTP handlers.
pub mod job_registry {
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
}

pub const JOB_REGISTRY: &[&[crate::http::jobs::Job]] = &[
    job_registry::identity::JOBS,
    job_registry::sync_push::JOBS,
    job_registry::devices::JOBS,
    job_registry::dictation::JOBS,
    job_registry::bots::JOBS,
    job_registry::conversations::JOBS,
    job_registry::runtime::JOBS,
    job_registry::approvals::JOBS,
    job_registry::todos::JOBS,
    job_registry::routines::JOBS,
    job_registry::jobs::JOBS,
    job_registry::groups::JOBS,
    job_registry::attachments::JOBS,
    job_registry::models::JOBS,
    job_registry::vault::JOBS,
    job_registry::connectors::JOBS,
    job_registry::feishu::JOBS,
    job_registry::wecom::JOBS,
    job_registry::finance::JOBS,
    job_registry::external_bots::JOBS,
    job_registry::teams::JOBS,
    job_registry::cli_environment::JOBS,
    job_registry::cli_sessions::JOBS,
    job_registry::library::JOBS,
    job_registry::memory::JOBS,
];
