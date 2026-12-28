//! Optional application-scoped grants. Pairing establishes identity, not
//! permission to watch an embedded desktop. This state never persists trust.
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::ClientStatus;
use tokio::sync::watch;
use windowcast_identity::PeerId;
use windowcast_protocol::{BackendKind, WindowInfo, WindowKind, SECURE_DESKTOP_WINDOW_ID};

/// A streaming-only consent for an authenticated viewer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamGrant {
    /// Matching game windows, never a whole display or Windows secure desktop.
    /// Empty matches no windows. Only native per-window capture is allowed.
    GameWindows(Vec<String>),
    /// The explicitly approved desktop, including its listed ordinary windows.
    /// Does not grant secure desktop, shells or other auxiliary services.
    Desktop,
}

impl StreamGrant {
    pub(crate) fn permits_window(&self, window: &WindowInfo) -> bool {
        if window.id == SECURE_DESKTOP_WINDOW_ID {
            return false;
        }
        match self {
            Self::Desktop => true,
            Self::GameWindows(globs) => {
                if globs.is_empty()
                    || window.kind == WindowKind::Display
                    || window.id.display_index().is_some()
                {
                    return false;
                }
                windowcast_accounts::Policy::default()
                    .decide(None, "")
                    .limited_to(globs)
                    .window_allowed(&window.app_id, &window.title)
            }
        }
    }

    pub(crate) fn permits_backend(&self, backend: BackendKind) -> bool {
        match self {
            Self::GameWindows(_) => backend == BackendKind::Native,
            Self::Desktop => matches!(backend, BackendKind::Native | BackendKind::Desktop),
        }
    }
}

/// An embedded host may verify its current persisted application consent
/// at every direct and carried admission, in addition to its in-memory map.
pub type GrantValidator = Arc<dyn Fn(&PeerId) -> bool + Send + Sync>;

struct Active {
    status: ClientStatus,
    grant: Option<StreamGrant>,
    revoke: watch::Sender<bool>,
    input_revoked: Arc<AtomicBool>,
}

pub(crate) struct AdmissionLease {
    pub(crate) grant: Option<StreamGrant>,
    pub(crate) revoked: watch::Receiver<bool>,
    pub(crate) input_revoked: Arc<AtomicBool>,
}

#[derive(Default)]
pub(crate) struct Admission {
    grants: Option<HashMap<PeerId, StreamGrant>>,
    validator: Option<GrantValidator>,
    active: HashMap<u64, Active>,
}

impl Admission {
    /// Outer None means no consent; inner None means standalone, unrestricted.
    pub(crate) fn scope(&self, peer: &PeerId) -> Option<Option<StreamGrant>> {
        if self
            .validator
            .as_ref()
            .is_some_and(|validate| !validate(peer))
        {
            return None;
        }
        scope(&self.grants, peer)
    }

    pub(crate) fn set_grants(&mut self, grants: Option<HashMap<PeerId, StreamGrant>>) {
        self.set_validated_grants(grants, None);
    }

    pub(crate) fn set_validated_grants(
        &mut self,
        grants: Option<HashMap<PeerId, StreamGrant>>,
        validator: Option<GrantValidator>,
    ) {
        for active in self.active.values() {
            if scope(&grants, &active.status.peer) != Some(active.grant.clone())
                || validator
                    .as_ref()
                    .is_some_and(|validate| !validate(&active.status.peer))
            {
                // Never reauthorize an existing lease, even if consent is granted again.
                active.input_revoked.store(true, Ordering::Release);
                active.revoke.send_replace(true);
            }
        }
        self.grants = grants;
        self.validator = validator;
    }

    pub(crate) fn register(&mut self, serial: u64, status: ClientStatus) -> Option<AdmissionLease> {
        let grant = self.scope(&status.peer)?;
        let (revoke, revoked) = watch::channel(false);
        let input_revoked = Arc::new(AtomicBool::new(false));
        self.active.insert(
            serial,
            Active {
                status,
                grant: grant.clone(),
                revoke,
                input_revoked: Arc::clone(&input_revoked),
            },
        );
        Some(AdmissionLease {
            grant,
            revoked,
            input_revoked,
        })
    }

    pub(crate) fn clients(&self) -> Vec<ClientStatus> {
        self.active.values().map(|a| a.status.clone()).collect()
    }

    pub(crate) fn remove(&mut self, serial: u64) {
        self.active.remove(&serial);
    }
}

fn scope(
    grants: &Option<HashMap<PeerId, StreamGrant>>,
    peer: &PeerId,
) -> Option<Option<StreamGrant>> {
    match grants {
        None => Some(None),
        Some(grants) => grants.get(peer).cloned().map(Some),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use windowcast_protocol::{ContentHint, WindowId};

    fn status(peer: PeerId) -> ClientStatus {
        ClientStatus {
            peer,
            address: "test".into(),
            since: Instant::now(),
            account: None,
        }
    }

    fn window(id: WindowId, kind: WindowKind, title: &str) -> WindowInfo {
        WindowInfo {
            id,
            title: title.into(),
            app_id: title.into(),
            width: 32,
            height: 32,
            focused: false,
            content: ContentHint::Game,
            owner: None,
            kind,
            position: None,
        }
    }

    #[test]
    fn typed_game_permission_never_includes_desktops_even_with_a_wildcard() {
        let game = window(WindowId(7), WindowKind::Normal, "Game");
        let display = window(WindowId::display(0), WindowKind::Display, "Display");
        let secure = window(
            SECURE_DESKTOP_WINDOW_ID,
            WindowKind::Normal,
            "Secure desktop",
        );
        let grant = StreamGrant::GameWindows(vec!["*".into()]);
        assert!(grant.permits_window(&game));
        assert!(!grant.permits_window(&display));
        assert!(!grant.permits_window(&secure));
        assert!(!grant.permits_backend(BackendKind::Desktop));
        assert!(grant.permits_backend(BackendKind::Native));
        assert!(!StreamGrant::GameWindows(vec![]).permits_window(&game));
        assert!(StreamGrant::Desktop.permits_window(&display));
        assert!(!StreamGrant::Desktop.permits_window(&secure));
    }

    #[test]
    fn external_validator_denies_future_admission_and_revokes_only_its_viewer() {
        let a = PeerId([7; 32]);
        let b = PeerId([8; 32]);
        let allowed = Arc::new(AtomicBool::new(true));
        let gate = Arc::clone(&allowed);
        let validator: GrantValidator =
            Arc::new(move |peer| *peer != a || gate.load(Ordering::Acquire));
        let grants = HashMap::from([(a, StreamGrant::Desktop), (b, StreamGrant::Desktop)]);
        let mut admission = Admission::default();
        admission.set_validated_grants(Some(grants.clone()), Some(validator.clone()));
        let a_lease = admission.register(1, status(a)).unwrap();
        let b_lease = admission.register(2, status(b)).unwrap();
        allowed.store(false, Ordering::Release);
        // The persisted check runs during admission, even before the
        // embedding application's next periodic grant reconciliation.
        assert!(admission.register(3, status(a)).is_none());
        admission.set_validated_grants(Some(grants), Some(validator));
        assert!(*a_lease.revoked.borrow());
        assert!(!*b_lease.revoked.borrow());
    }

    #[test]
    fn consent_downgrade_and_regrant_never_revive_an_old_lease() {
        let a = PeerId([1; 32]);
        let b = PeerId([2; 32]);
        let mut admission = Admission::default();
        assert!(admission.register(0, status(a)).is_some());
        admission.set_grants(Some(HashMap::new()));
        assert!(admission.register(1, status(a)).is_none());
        admission.set_grants(Some(HashMap::from([
            (a, StreamGrant::Desktop),
            (b, StreamGrant::GameWindows(vec!["Game".into()])),
        ])));
        let a_lease = admission.register(2, status(a)).unwrap();
        let b_lease = admission.register(3, status(b)).unwrap();
        let changed = HashMap::from([
            (a, StreamGrant::GameWindows(vec!["Game".into()])),
            (b, StreamGrant::GameWindows(vec!["Game".into()])),
        ]);
        admission.set_grants(Some(changed));
        assert!(*a_lease.revoked.borrow());
        assert!(a_lease.input_revoked.load(Ordering::Acquire));
        assert!(!*b_lease.revoked.borrow());
        admission.set_grants(Some(HashMap::from([(a, StreamGrant::Desktop)])));
        assert!(*a_lease.revoked.borrow());
        assert!(*b_lease.revoked.borrow());
        assert!(admission.register(4, status(b)).is_none());
        assert!(!*admission.register(5, status(a)).unwrap().revoked.borrow());
    }
}
