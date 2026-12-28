#[cfg(unix)]
use crate::probes::{Authority, Channel, Cut, Node, ReadWindow, deadline, live, signed::Bridge};
/// The gateway composition root passes the existing signed W backend,
/// the live monitor and the deadline from this startup permit.
#[cfg(unix)]
pub struct Startup {
    pub cut: Cut,
    pub window: ReadWindow,
    pub samples: live::Samples,
    pub node: Node,
    pub authority: Authority,
    pub workspace: crate::domains::identity::Backend,
}

#[cfg(unix)]
impl Startup {
    /// The service-owned run/probes directory, separate from control/.
    pub async fn serve(
        self,
        root: &std::path::Path,
        service_uid: u32,
        controller_uid: u32,
    ) -> std::io::Result<()> {
        if self.cut.probe_deadline_ms.is_none() {
            return Ok(());
        }
        if deadline(&self.cut).is_none() || self.cut.permit.revoked.is_cancelled() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "probe startup permit inactive",
            ));
        }
        let crate::domains::identity::Endpoint::Unix(path) = self.workspace.endpoint else {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        };
        let bridge = Bridge::private(&path, self.workspace.key)
            .map_err(|_| std::io::ErrorKind::PermissionDenied)?;
        let (out, rx) = tokio::sync::mpsc::channel(16);
        let live = live::Live::new(&self.cut, self.samples, out);
        let Some(channel) =
            Channel::new(self.cut, live, self.node, self.authority).bind_window(self.window)
        else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "probe startup window unavailable",
            ));
        };
        let bridge = bridge.for_channel(&channel);
        bridge
            .serve_with(
                rx,
                crate::probes::serve(channel, root, service_uid, controller_uid),
            )
            .await
    }
}
