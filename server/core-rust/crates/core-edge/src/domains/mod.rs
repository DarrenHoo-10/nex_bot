pub mod dictation;
pub mod finance;
pub mod identity;
pub mod public_assets;
pub mod shared_feishu;
pub mod sync_push;
pub mod wecom;

pub const REGISTRY: &[&[crate::http::Route]] = &[
    public_assets::ROUTES,
    identity::ROUTES,
    sync_push::ROUTES,
    dictation::ROUTES,
    shared_feishu::ROUTES,
    wecom::ROUTES,
    finance::ROUTES,
];

pub const INTERNAL_REGISTRY: &[&[crate::http::Route]] = &[
    identity::INTERNAL_ROUTES,
    sync_push::INTERNAL_ROUTES,
    dictation::INTERNAL_ROUTES,
    shared_feishu::INTERNAL_ROUTES,
    wecom::INTERNAL_ROUTES,
    finance::INTERNAL_ROUTES,
];
