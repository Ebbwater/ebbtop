//! Connection setup, separated from presentation (issue 59).
//!
//! The first-run wizard and the Settings panes ask the same questions before a
//! host exists, and answering them twice is how two surfaces drift apart:
//!
//! * which input a Test covers ([`TestedInput`]);
//! * whether a landed result still belongs to an input anyone holds
//!   ([`Probes`]);
//! * whether Save may write what is typed right now ([`save_eligible`]).
//!
//! Plus the two credential decisions both panes have to state the same way:
//! what a refused platform store means for the session ([`CredentialWrite`]) and
//! which scope a Save records for the source it writes ([`saved_scope`]).
//!
//! Drawing stays in `app.rs`, and so does every call into the platform
//! credential store (`store::save_token_for`) and into the network
//! (`client::probe_once`). This module only holds the state transitions, so a
//! case one pane gets right cannot silently be wrong in the other.
//!
//! Where the two entry points do not agree, they keep their own step and only
//! share what both mean:
//!
//! | Case | Wizard (`onboarding()`) | Settings (`settings()`) |
//! |---|---|---|
//! | A Test's identity | name + address + effective credential | the normalized address |
//! | Save gated on a pass | yes, for exactly the current fields | no (it edits an existing source) |
//! | A failed Test | refutes the pane's only record | drops that URL's record only |
//! | A source switch | drops every pass (`reset`) | keeps the other sources' passes |
//! | Address edited | the pass stays, Save stays locked | the URL's record is abandoned |
//! | Credential store refuses | session keeps the token (the saved source is live) | session keeps it, note says so |
//! | Store refusal off the live source | — | add row says NOT saved |
//! | Paired `read_only` scope | carried to the saved source | a blank Save keeps it |

use ebbtop_core::client;

use crate::store::TokenSource;

/// Identity of one connection Test: the exact values a green result covers.
///
/// The wizard's Save path normalizes the address the way the source will store
/// it. The Settings panes key on the address text already stored for the row,
/// which is the same text their Test ran against, so both are self-consistent
/// even though only the wizard normalizes here.
///
/// Name and address are normalized the way the source will store them, so the
/// identity Save compares against is the identity that was probed. The token is
/// the *effective* one (a `/pair`-issued token stands in for an empty field), so
/// a paired host never has to have its secret retyped to pass the gate.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct TestedInput {
    pub name: String,
    /// Normalized `ws(s)://host:port/path`, empty when the typed address cannot
    /// be normalized — which is what keeps Save locked on a typo.
    pub url: String,
    /// Effective credential: what was typed, else the paired one.
    pub token: String,
}

impl TestedInput {
    /// Build from the fields as typed: name trimmed, address normalized, token
    /// cleaned (the same three normalizations the source row stores).
    pub fn new(name: &str, url: &str, token: &str) -> Self {
        Self {
            name: name.trim().to_string(),
            url: client::normalize_base_url(url).unwrap_or_default(),
            token: client::clean_token(token),
        }
    }

    /// All three present, so Save has something to store.
    pub fn is_complete(&self) -> bool {
        !self.name.is_empty() && !self.url.is_empty() && !self.token.is_empty()
    }
}

impl std::fmt::Debug for TestedInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the token: this type reaches `Onboard`'s `Debug`, which can
        // reach a log (same rule as the wizard struct itself).
        // The address can carry a query string, and a pasted
        // `ws://h/ws?token=...` must not reach a log through this either.
        let url = self.url.split('?').next().unwrap_or("");
        f.debug_struct("TestedInput")
            .field("name", &self.name)
            .field("url", &url)
            .field("token", &(!self.token.is_empty()).then_some("***"))
            .finish()
    }
}

/// What a connection Test landed as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeResult {
    Passed,
    Failed,
}

/// Session record of connection Tests: the input one is in flight for, and the
/// inputs a Test passed for.
///
/// A Test names the input it was *started* for ([`Self::start`]), and a landed
/// result may only be recorded against that input. That single rule is what
/// keeps an obsolete success from authorizing a changed input:
///
/// * an edit while the Test is in flight leaves the earlier record where it was
///   and keeps Save locked (the wizard draws that as "fields changed since the
///   last green Test");
/// * a Test started again replaces the earlier one, so the replaced result can
///   no longer be recorded at all;
/// * an abandoned input ([`Self::abandon`]: an edited address, a removed source)
///   drops its record *and* any Test still in flight for it, so a late success
///   cannot mark a row nobody holds any more.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Probes<K> {
    pending: Option<K>,
    passed: Vec<K>,
}

impl<K: Clone + PartialEq> Probes<K> {
    /// A Test was started for `key`, replacing any earlier one.
    pub fn start(&mut self, key: K) {
        self.pending = Some(key);
    }

    /// Settle the in-flight Test with `result`, returning the input it is
    /// recorded against. `None` means no Test is pending — an abandoned or
    /// replaced one — and nothing is recorded.
    pub fn settle(&mut self, result: ProbeResult) -> Option<K> {
        let key = self.pending.take()?;
        match result {
            ProbeResult::Passed => {
                if !self.passed.contains(&key) {
                    self.passed.push(key.clone());
                }
            }
            ProbeResult::Failed => self.passed.retain(|k| k != &key),
        }
        Some(key)
    }

    /// Settle the in-flight Test for a pane that shows one connection at a time
    /// (the wizard). It holds at most one record, so a result *replaces*
    /// whatever the pane held: a failure refutes it, and a pass for new values
    /// does not leave the previous pass standing (Settings keeps one record per
    /// source and calls [`Self::settle`]).
    pub fn settle_single(&mut self, result: ProbeResult) -> Option<K> {
        let key = self.settle(result)?;
        self.passed.clear();
        if result == ProbeResult::Passed {
            self.passed.push(key.clone());
        }
        Some(key)
    }

    /// Did a Test pass for `key` this session? Generic over what the key
    /// borrows as, so a caller holding the `&str` a URL normalized from never
    /// has to build the owned key to ask.
    pub fn passed<Q: ?Sized + PartialEq>(&self, key: &Q) -> bool
    where
        K: std::borrow::Borrow<Q>,
    {
        self.passed.iter().any(|k| k.borrow() == key)
    }

    /// Did any Test pass this session? Drives the wizard's stale-fields note,
    /// which says why Save is locked even though a Test once went green.
    pub fn has_pass(&self) -> bool {
        !self.passed.is_empty()
    }

    /// The pane now holds a different connection (a discovered host was picked,
    /// a pairing exchange landed): drop every pass *and* any Test still in
    /// flight, because a result for the host the user left must not be reported
    /// against the new one — it would read as a Test of a host never tested.
    pub fn reset(&mut self) {
        self.pending = None;
        self.passed.clear();
    }

    /// `key` is gone: drop its record and any Test still in flight for it.
    pub fn abandon<Q: ?Sized + PartialEq>(&mut self, key: &Q)
    where
        K: std::borrow::Borrow<Q>,
    {
        self.passed.retain(|k| k.borrow() != key);
        if self.pending.as_ref().is_some_and(|k| k.borrow() == key) {
            self.pending = None;
        }
    }
}

/// Whether Save may write what is typed right now: a Test passed for exactly
/// these values, and every value is present.
///
/// One definition for the Save button, for the Save action itself and for the
/// note drawn beside them, so a locked button cannot be argued around.
pub fn save_eligible(current: &TestedInput, probes: &Probes<TestedInput>) -> bool {
    current.is_complete() && probes.passed(current)
}

/// What writing a typed credential did, as every entry point has to report it.
///
/// The pane calls the platform store; this only decides what the session does
/// with the answer. A refusal never aborts a Save (a locked keyring must not
/// wall off a first run), but the session can hold the token in memory only when
/// the write targets the source that owns the live connection: promising
/// `TokenSessionOnly` for a token nothing holds is false, which is what the
/// issue-39 review caught.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CredentialWrite {
    /// The OS store took it.
    Stored,
    /// Refused, and this session keeps the token in memory instead.
    Session(String),
    /// Refused, and nothing holds the token: the pane must say it was not
    /// saved rather than implying it was.
    NotStored(String),
}

impl CredentialWrite {
    /// Resolve a store result. `for_live_source` is whether the source this
    /// write is for is the one the session is connected to (Settings' active
    /// source, or the first source that is about to become active).
    pub fn new(for_live_source: bool, result: Result<(), String>) -> Self {
        match result {
            Ok(()) => Self::Stored,
            Err(reason) if for_live_source => Self::Session(reason),
            Err(reason) => Self::NotStored(reason),
        }
    }

    /// What the client reads its credential from, for the Settings row.
    pub fn token_source(&self) -> TokenSource {
        match self {
            Self::Stored => TokenSource::Keyring,
            Self::Session(r) | Self::NotStored(r) => TokenSource::Error(r.clone()),
        }
    }

    /// The refusal reason, when the store refused.
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Stored => None,
            Self::Session(r) | Self::NotStored(r) => Some(r),
        }
    }
}

/// The scope a Save records for the source it writes.
///
/// A token the user typed is the operator's own manual token, so it is full
/// scope everywhere; with nothing typed, the source keeps the scope its
/// credential already carries — the `/pair` scope in the wizard, the stored one
/// in Settings. A read-only pairing therefore survives a Save that changes the
/// address, and is widened only by an actual typed token.
pub fn saved_scope(typed_token: bool, carried: client::Scope) -> client::Scope {
    if typed_token {
        client::Scope::Full
    } else {
        carried
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(name: &str, url: &str, token: &str) -> TestedInput {
        TestedInput::new(name, url, token)
    }

    /// The identity a Test is keyed by is the identity Save compares against:
    /// name trimmed, bare address expanded, token cleaned, and a paired token
    /// standing in for the empty field.
    #[test]
    fn tested_input_is_the_identity_the_source_stores() {
        let a = input("  host-a  ", "host-a", "tok");
        assert_eq!(a.name, "host-a");
        assert_eq!(a.url, "ws://host-a:45976/ws");
        assert_eq!(a.token, "tok");
        // A paired credential arrives as the effective token, and an address
        // typed in full normalizes to itself.
        let b = input("host-a", "ws://host-a:45976/ws", "pai red");
        assert_eq!(b.url, a.url);
        assert_eq!(b.token, "paired");
        assert_eq!(a, input("host-a", "ws://host-a:45976/ws", "tok"));
        // An address that cannot be normalized is an empty identity, so Save
        // stays locked on it.
        let bad = input("h", "http://not-ws/ws", "t");
        assert!(bad.url.is_empty());
        assert!(!bad.is_complete());
    }

    /// A `Debug` print of the identity must never carry the secret.
    #[test]
    fn a_debug_print_never_carries_the_token() {
        let d = format!("{:?}", input("h", "ws://h/ws", "DUMMYSENTINEL"));
        assert!(!d.contains("DUMMYSENTINEL"), "debug print leaked: {d}");
        assert!(d.contains("***"), "no masked marker: {d}");
    }

    /// A result is recorded against the input its Test was started for, never
    /// against whatever the fields hold by the time it lands.
    #[test]
    fn a_completion_is_recorded_for_the_input_it_tested() {
        let tested = input("h", "ws://192.0.2.10/ws", "old");
        let edited = input("h", "ws://192.0.2.10/ws", "new");
        let mut probes = Probes::default();
        probes.start(tested.clone());
        assert_eq!(probes.settle(ProbeResult::Passed), Some(tested.clone()));
        assert!(probes.passed(&tested), "its own input must pass");
        assert!(
            !probes.passed(&edited),
            "an obsolete success must not cover edited values"
        );
        assert!(!save_eligible(&edited, &probes));
        assert!(save_eligible(&tested, &probes));
    }

    /// A Test that was replaced or abandoned cannot record anything: this is
    /// the stale-completion rule, and it is what a late success must not get
    /// around.
    #[test]
    fn a_replaced_or_abandoned_test_records_nothing() {
        let first = input("h", "ws://192.0.2.10/ws", "t");
        let second = input("h", "ws://192.0.2.11/ws", "t");
        let mut probes = Probes::default();
        probes.start(first.clone());
        // The user tests again before the first result lands.
        probes.start(second.clone());
        assert_eq!(
            probes.settle(ProbeResult::Passed),
            Some(second.clone()),
            "the in-flight Test is the one that settles"
        );
        assert_eq!(probes.settle(ProbeResult::Passed), None, "nothing pending");
        assert!(probes.passed(&second));
        assert!(!probes.passed(&first));

        // An abandoned input drops its pending Test: a completion for it then
        // lands against nothing at all.
        let mut probes = Probes::default();
        probes.start(first.clone());
        probes.abandon(&first);
        assert_eq!(
            probes.settle(ProbeResult::Passed),
            None,
            "an abandoned Test must record nothing"
        );
        assert!(!probes.passed(&first));
    }

    /// A failure drops the record it refutes and says nothing about the others;
    /// `reset` is the wizard's one-input-at-a-time version of the same rule.
    #[test]
    fn a_failure_drops_only_what_it_refutes() {
        let a = input("a", "ws://a/ws", "t");
        let b = input("b", "ws://b/ws", "t");
        let mut probes = Probes::default();
        probes.start(a.clone());
        probes.settle(ProbeResult::Passed);
        probes.start(b.clone());
        probes.settle(ProbeResult::Failed);
        assert!(probes.passed(&a), "another input's pass must survive");
        assert!(!probes.passed(&b));

        // A key that passes, is tested again and fails loses its own record.
        probes.start(a.clone());
        probes.settle(ProbeResult::Failed);
        assert!(!probes.passed(&a), "the refuted pass must be gone");

        probes.start(b.clone());
        probes.settle(ProbeResult::Passed);
        assert!(probes.has_pass());
        probes.reset();
        assert!(!probes.has_pass(), "a new host inherits nothing");
    }

    /// The single-record pane holds exactly one pass: a pass for new values
    /// replaces the previous one, so the wizard never holds records for two
    /// sets of fields at once.
    #[test]
    fn a_single_connection_pane_holds_only_its_latest_pass() {
        let a = input("a", "ws://a/ws", "t");
        let b = input("b", "ws://b/ws", "t");
        let mut probes = Probes::default();
        probes.start(a.clone());
        probes.settle_single(ProbeResult::Passed);
        probes.start(b.clone());
        probes.settle_single(ProbeResult::Passed);
        assert!(probes.passed(&b), "the latest pass is held");
        assert!(
            !probes.passed(&a),
            "an earlier pass must not survive a newer one"
        );
    }

    /// The wizard shows one connection at a time: a failure refutes its only
    /// record, while a host the fields were switched to drops the pass but not
    /// the Test that is still running for its own input.
    #[test]
    fn a_single_connection_pane_drops_its_only_pass() {
        let a = input("a", "ws://a/ws", "t");
        let b = input("b", "ws://b/ws", "t");
        let mut probes = Probes::default();
        probes.start(a.clone());
        probes.settle_single(ProbeResult::Passed);
        assert!(probes.passed(&a));
        // A failure anywhere refutes the pane's record.
        probes.start(b.clone());
        assert_eq!(probes.settle_single(ProbeResult::Failed), Some(b.clone()));
        assert!(!probes.has_pass(), "a failure must leave no pass behind");

        // Taking on a different connection drops the pass and the Test that is
        // still running for the old one: a late result for a host the user
        // left must not be reported as a Test of the new host.
        probes.start(a.clone());
        probes.settle_single(ProbeResult::Passed);
        probes.start(a.clone());
        probes.reset();
        assert!(!probes.passed(&a));
        assert_eq!(
            probes.settle_single(ProbeResult::Passed),
            None,
            "the abandoned Test must land against nothing"
        );
        assert!(!probes.has_pass());
    }

    /// Save needs both halves: every value present, and a pass for exactly
    /// these values.
    #[test]
    fn save_needs_a_pass_for_exactly_the_current_values() {
        let current = input("h", "ws://h/ws", "t");
        let mut probes = Probes::default();
        assert!(!save_eligible(&current, &probes), "no Test has passed");
        probes.start(current.clone());
        probes.settle(ProbeResult::Passed);
        assert!(save_eligible(&current, &probes));
        // A missing value locks it even with a pass for the exact triple.
        let mut incomplete = current.clone();
        incomplete.token.clear();
        assert!(!save_eligible(&incomplete, &probes));
    }

    /// A typed token is the operator's manual token (full scope); a blank Save
    /// keeps the scope the credential came with, so `/pair`'s read-only scope
    /// is not widened by an address edit.
    #[test]
    fn a_typed_token_is_full_scope_and_a_blank_one_keeps_the_carried_scope() {
        assert_eq!(
            saved_scope(true, client::Scope::ReadOnly),
            client::Scope::Full
        );
        assert_eq!(
            saved_scope(false, client::Scope::ReadOnly),
            client::Scope::ReadOnly
        );
        assert_eq!(saved_scope(false, client::Scope::Full), client::Scope::Full);
    }

    /// A refused store keeps the token only for the source that owns the live
    /// connection; otherwise the pane has to say it was not stored. Either way
    /// the refusal is available to report and never blocks the flow.
    #[test]
    fn a_refused_store_keeps_the_token_only_for_the_live_source() {
        let kept = CredentialWrite::new(true, Err("locked keyring".into()));
        assert_eq!(kept, CredentialWrite::Session("locked keyring".into()));
        assert_eq!(
            kept.token_source(),
            TokenSource::Error("locked keyring".into())
        );
        assert_eq!(kept.reason(), Some("locked keyring"));

        let dropped = CredentialWrite::new(false, Err("locked keyring".into()));
        assert_eq!(dropped, CredentialWrite::NotStored("locked keyring".into()));
        assert!(dropped.reason().is_some());

        let stored = CredentialWrite::new(true, Ok(()));
        assert_eq!(stored, CredentialWrite::Stored);
        assert_eq!(stored.token_source(), TokenSource::Keyring);
        assert_eq!(stored.reason(), None);
    }
}
