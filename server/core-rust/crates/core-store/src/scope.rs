use crate::events::{
    Change, Committed, Cursor, Effect, EffectState, InputKey, InputReceipt, ReceiptState,
};
use core_domain::Result;
use core_domain::access::{EffectKey, RequestHash, WorkspaceContext, WriteFence};

/// The implementation owns its connection. Read and write start after binding
/// app.wid; writes also hold the matching authority lock through commit.
pub trait Store: Send + Sync {
    type Read: ReadTx;
    type Write: WriteTx;

    fn read(&self, context: &WorkspaceContext) -> impl Future<Output = Result<Self::Read>> + Send;
    fn write(
        &self,
        context: &WorkspaceContext,
        fence: &WriteFence,
    ) -> impl Future<Output = Result<Self::Write>> + Send;
}

/// Scoped queries are also available inside a write on the same connection.
/// Dropping a transaction without committing rolls it back.
pub trait ReadTx: Send {
    fn context(&self) -> &WorkspaceContext;
    fn cursor(&mut self) -> impl Future<Output = Result<Cursor>> + Send;
    fn receipt(
        &mut self,
        key: &InputKey,
        hash: RequestHash,
    ) -> impl Future<Output = Result<Option<InputReceipt>>> + Send;
    fn effect_state(
        &mut self,
        key: &EffectKey,
    ) -> impl Future<Output = Result<Option<EffectState>>> + Send;
}

pub trait WriteTx: ReadTx {
    /// A new reservation must be completed in this transaction before commit.
    fn reserve_input(
        &mut self,
        key: InputKey,
        hash: RequestHash,
    ) -> impl Future<Output = Result<ReceiptState>> + Send;
    fn complete_input(
        &mut self,
        key: &InputKey,
        receipt: InputReceipt,
    ) -> impl Future<Output = Result<()>> + Send;
    /// Explicitly ordered changes publish at commit, including an explicit
    /// state receipt. Ordinary projection invalidations may be coalesced.
    fn append_event(&mut self, change: Change) -> impl Future<Output = Result<()>> + Send;
    fn enqueue(&mut self, effect: Effect) -> impl Future<Output = Result<EffectKey>> + Send;
    fn commit(self) -> impl Future<Output = Result<Committed>> + Send;
}
