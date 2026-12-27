//! Workspace construction before the router or job runner is cloned.
pub(crate) use channels::ReceiverGate;
mod channels;
use crate::{
    WorkspaceState,
    domains::{
        external_bots::{External, Signals},
        groups::Groups,
        library,
        models::Models,
    },
};
pub use channels::{EdgeRequest, SignedEdge, SummaryModel, WorkspaceFinance, WorkspaceWecom};
use core_domain::domains::library::{Retrieval, reminders};
use core_domain::{
    access::WorkspaceId,
    domains::{external_bots::net::Transport, runtime::ToolRecheck},
    legacy_crypto::WorkspaceCipher,
};
use core_store::{
    domains::{
        identity::{ModelEvents, ModelLinks},
        memory::LibraryBridge,
        runtime::bridge::{Bridge, MailQueries, MailServices, OrganizerSources},
    },
    postgres::{PgRead, PgWrite},
};
use std::sync::Arc;

pub struct WorkspaceLibrary {
    pub bridge: LibraryBridge,
    pub retrieval: Box<dyn Retrieval>,
    pub cipher: WorkspaceCipher,
    pub reminders: Box<dyn reminders::Reader<PgRead>>,
    pub publisher: Box<dyn reminders::Publisher<PgWrite>>,
}

pub struct ExternalRuntime<A, O = OrganizerSources> {
    pub bridge: Bridge<A>,
    pub organizers: O,
    pub transport: Box<dyn Transport>,
    pub origin: String,
    pub groups: Option<Arc<Groups>>,
}

impl WorkspaceState {
    /// Install the real D27 resolver and route submissions to the same
    /// registered D22 service. The resolver owns no outgoing port.
    pub fn with_memory_organizer<A: MailServices + MailQueries<PgRead> + 'static>(
        self,
        wid: WorkspaceId,
        runtime: ExternalRuntime<
            A,
            Arc<dyn core_domain::domains::external_bots::organizer::Sources<PgWrite>>,
        >,
        config: crate::domains::memory::Config,
    ) -> core_domain::Result<Self> {
        let state = self.with_external_runtime(
            wid,
            ExternalRuntime {
                bridge: runtime.bridge,
                origin: runtime.origin,
                groups: runtime.groups,
                transport: runtime.transport,
                organizers: OrganizerSources {
                    library: runtime.organizers,
                    memory: Arc::new(core_store::domains::memory::MemoryOrganizer { wid }),
                },
            },
        );
        let external = state.service::<External>()?;
        Ok(state.with_service(config.with_organizer(external)))
    }

    pub fn with_external_runtime<A: MailServices + MailQueries<PgRead> + 'static>(
        self,
        wid: WorkspaceId,
        runtime: ExternalRuntime<A>,
    ) -> Self {
        let (port, reader) = runtime.bridge.with_organizers(wid, runtime.organizers);
        self.with_service(External {
            port: Box::new(port),
            reader: Box::new(reader),
            transport: runtime.transport,
            origin: runtime.origin,
            groups: runtime.groups,
            signals: Signals::default(),
        })
    }
    pub fn with_runtime_models<E: ModelEvents + 'static>(
        self,
        cipher: Arc<WorkspaceCipher>,
        links: ModelLinks<E>,
        policy: Arc<dyn ToolRecheck<PgWrite>>,
        disabled: bool,
    ) -> Self {
        self.with_service(Models::with_runtime(cipher, links, policy, disabled))
    }
    pub fn with_workspace_library(self, runtime: WorkspaceLibrary) -> Self {
        self.with_service(library::Services {
            reader: Box::new(runtime.bridge.clone()),
            memory: Box::new(runtime.bridge),
            retrieval: runtime.retrieval,
            cipher: runtime.cipher,
            reminders: runtime.reminders,
            publisher: runtime.publisher,
        })
    }
}
