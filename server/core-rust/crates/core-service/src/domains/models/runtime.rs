use super::*;
use core_domain::domains::runtime::ToolRecheck;
use core_store::domains::{
    identity::{ModelEvents, ModelLinks},
    runtime::RuntimeImages,
};

impl Models {
    /// Wire D08 with the very same workspace key and session authority as
    /// D15. The caller retains its existing audit and task status sinks.
    pub fn with_runtime<E: ModelEvents + 'static>(
        cipher: Arc<WorkspaceCipher>,
        links: ModelLinks<E>,
        policy: Arc<dyn ToolRecheck<PgWrite>>,
        disabled: bool,
    ) -> Self {
        let links = ModelLinks {
            auth: links.auth,
            network: links.network,
            events: RuntimeImages::new(links.events, policy, cipher.clone()),
        };
        Self::new(cipher, Arc::new(links), disabled)
    }
}
