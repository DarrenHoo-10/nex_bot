//! One cache per active PgStore. A reader takes a ticket *before* opening
//! its repeatable-read snapshot. A commit invalidates that ticket before
//! sending COMMIT and readers bypass the cache until the outcome is known.
//! No process mutex is held while awaiting SQL or another reader.
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashMap},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::sync::OnceCell;

pub(crate) type CliRows = Vec<Arc<Value>>;
pub(crate) struct Inbox {
    pub owner: String,
    // Unread counts and message ids only. Never keep bodies, reports or secrets.
    pub entries: HashMap<String, (Value, Option<String>, Option<String>)>,
}

#[derive(Default)]
pub(super) struct Views {
    inbox: Slot<Inbox>,
    cli: Slot<CliRows>,
}

pub(crate) struct Fill<T> {
    pub data: OnceCell<Arc<T>>,
    pub previous: Option<Arc<T>>,
    pub dirty: BTreeSet<String>,
}
impl<T> Default for Fill<T> {
    fn default() -> Self {
        Self {
            data: OnceCell::new(),
            previous: None,
            dirty: BTreeSet::new(),
        }
    }
}

struct State<T> {
    writing: usize,
    fill: Arc<Fill<T>>,
}

struct Slot<T> {
    revision: AtomicU64,
    state: Mutex<State<T>>,
}
impl<T> Default for Slot<T> {
    fn default() -> Self {
        Self {
            revision: AtomicU64::new(0),
            state: Mutex::new(State {
                writing: 0,
                fill: Arc::default(),
            }),
        }
    }
}
impl<T> Slot<T> {
    fn ticket(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }
    fn read(&self, ticket: u64) -> Option<Arc<Fill<T>>> {
        let state = self.state.lock().ok()?;
        (state.writing == 0 && self.ticket() == ticket).then(|| state.fill.clone())
    }
    fn begin(&self, hint: &str) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.writing += 1;
        self.revision.fetch_add(1, Ordering::AcqRel);
        let old = &state.fill;
        let mut next = Fill::default();
        if let Ok(changed) = serde_json::from_str::<HashMap<String, bool>>(hint) {
            if let Some(filled) = old.data.get() {
                next.previous = Some(filled.clone());
            } else {
                next.previous = old.previous.clone();
                next.dirty.clone_from(&old.dirty);
            }
            next.dirty.extend(changed.into_keys());
            if next.previous.is_none() || next.dirty.len() > 128 {
                next = Fill::default();
            }
        }
        state.fill = Arc::new(next);
    }

    fn finish(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.writing -= 1;
        self.revision.fetch_add(1, Ordering::AcqRel);
    }
}

impl Views {
    pub(super) fn reader(self: &Arc<Self>) -> super::Reader {
        super::Reader {
            views: Some(self.clone()),
            inbox: self.inbox.ticket(),
            cli: self.cli.ticket(),
        }
    }
    pub(super) fn begin(&self, inbox: Option<&str>, cli: Option<&str>) {
        if let Some(keys) = inbox {
            self.inbox.begin(keys);
        }
        if let Some(keys) = cli {
            self.cli.begin(keys);
        }
    }
    pub(super) fn committed(&self, inbox: bool, cli: bool) {
        if inbox {
            self.inbox.finish();
        }
        if cli {
            self.cli.finish();
        }
    }
}

impl super::PgRead {
    pub(crate) fn inbox_cache_generation(&self) -> Option<Arc<Fill<Inbox>>> {
        self.mode.views.as_ref()?.inbox.read(self.mode.inbox)
    }
    pub(crate) fn cli_cache_generation(&self) -> Option<Arc<Fill<CliRows>>> {
        self.mode.views.as_ref()?.cli.read(self.mode.cli)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stale_loaders_do_not_repopulate_and_overlapping_writers_merge_keys() {
        let slot = Slot::<usize>::default();
        let original = slot.ticket();
        let old = slot.read(original).unwrap();
        old.data.set(Arc::new(1)).unwrap();
        slot.begin(r#"{"a":true}"#);
        let during = slot.ticket();
        slot.begin(r#"{"b":true}"#);
        slot.finish();
        assert!(slot.read(slot.ticket()).is_none());
        slot.finish();
        assert!(slot.read(original).is_none());
        assert!(slot.read(during).is_none());
        let refresh = slot.read(slot.ticket()).unwrap();
        assert_eq!(refresh.previous.as_deref(), Some(&1));
        assert_eq!(refresh.dirty, BTreeSet::from(["a".into(), "b".into()]));
        slot.begin("*");
        slot.finish();
        refresh.data.set(Arc::new(2)).unwrap();
        let fresh = slot.read(slot.ticket()).unwrap();
        assert!(fresh.previous.is_none() && fresh.data.get().is_none());
    }
}
