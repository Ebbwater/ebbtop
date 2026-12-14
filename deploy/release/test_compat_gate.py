"""Source-presence gate for the release-compatibility policy.

`docs/release-compatibility.md` states the rule that would have
prevented the 0.5.3 incident: any auth/wire carrier change requires
dual support on both ends for at least one full release overlap before
either side drops the old form. A policy that nothing checks drifts
into a comment, so this gate ties each load-bearing claim in the
policy to the code (or test) that carries it:

- the policy document exists and states the overlap rule, the
  0.5.3 legacy fallback matrix row, the `min_agent_for_client`
  preflight entry, and the unknown-version principle;
- the cross-version integration tests exist under their gate names;
- the client's legacy fallback (`LegacyQuery` / `legacy_carrier` in
  `ebbtop-core/src/client.rs`) is present; and
- the GUI preflight table (`min_agent_for_client` in
  `ebbtop-gui/src/version.rs`) is present.

Limitation, deliberately: these are source-presence assertions. They
prove the policy, the tests, and the symbols cannot silently disappear
without this gate failing, but they cannot prove behaviour — a
fallback that is present but wrong still passes here. Behaviour is
`cargo test -p ebbtop-core --test cross_version_compat`, which runs
the real probe against a simulated pre-header agent. Run this suite
the way the release-workflow suite is run, either directly
(`python3 deploy/release/test_compat_gate.py`) or as
`python3 -m unittest deploy.release.test_compat_gate`.
"""

from __future__ import annotations

import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
POLICY = ROOT / "docs" / "release-compatibility.md"
CROSS_VERSION_TEST = (
    ROOT / "crates" / "ebbtop-core" / "tests" / "cross_version_compat.rs"
)
CLIENT = ROOT / "crates" / "ebbtop-core" / "src" / "client.rs"
VERSION = ROOT / "crates" / "ebbtop-gui" / "src" / "version.rs"


def read(path: Path) -> str:
    return path.read_text(encoding="utf-8")


class CompatibilityPolicyTests(unittest.TestCase):
    """The policy document states the rule and the matrix it replaces."""

    def test_the_policy_document_exists(self) -> None:
        self.assertTrue(
            POLICY.is_file(),
            "docs/release-compatibility.md must exist; the compatibility "
            "policy is a release artifact, not tribal knowledge",
        )

    def test_the_overlap_rule_is_stated(self) -> None:
        text = read(POLICY)
        self.assertIn(
            "one full release",
            text,
            "the policy must require dual support for at least one full "
            "release overlap before either side drops the old carrier form",
        )

    def test_the_pre_header_matrix_row_names_the_legacy_fallback(self) -> None:
        text = read(POLICY)
        self.assertIn(
            "0.5.3 legacy fallback",
            text,
            "the matrix must promise that a current client works against "
            "a pre-0.5.3 agent via the 0.5.3 legacy fallback",
        )

    def test_the_checklist_names_the_preflight_table(self) -> None:
        text = read(POLICY)
        self.assertIn(
            "min_agent_for_client",
            text,
            "the release checklist must require a min_agent_for_client "
            "entry in the same release as a breaking carrier change",
        )

    def test_unknown_version_is_never_assumed_old(self) -> None:
        text = read(POLICY)
        self.assertIn(
            "never assumed old",
            text,
            "the policy must state that an unknown version is never "
            "assumed old (no nag, no refusal from a guessed version)",
        )


class CrossVersionGateTests(unittest.TestCase):
    """The behavioural gate exists under the names the policy cites."""

    def test_the_cross_version_test_file_exists(self) -> None:
        self.assertTrue(
            CROSS_VERSION_TEST.is_file(),
            "crates/ebbtop-core/tests/cross_version_compat.rs must exist; "
            "the policy's cross-version test is part of the release gate",
        )

    def test_the_legacy_fallback_test_is_present(self) -> None:
        text = read(CROSS_VERSION_TEST)
        self.assertIn(
            "current_probe_connects_to_pre_header_agent_via_legacy_fallback",
            text,
            "the gate test proving the current probe reaches a "
            "pre-header agent via the legacy fallback is missing",
        )

    def test_the_wrong_token_test_is_present(self) -> None:
        text = read(CROSS_VERSION_TEST)
        self.assertIn(
            "current_probe_still_refuses_wrong_token_on_both_carriers",
            text,
            "the gate test proving a wrong token is still refused on "
            "both carriers is missing",
        )


class ClientFallbackPresenceTests(unittest.TestCase):
    """The client fallback the policy promises is in the source."""

    def test_the_legacy_carrier_is_present(self) -> None:
        text = read(CLIENT)
        self.assertIn(
            "LegacyQuery",
            text,
            "ebbtop-core/src/client.rs must carry the LegacyQuery "
            "TokenCarrier variant the fallback reports",
        )

    def test_the_legacy_carrier_path_is_present(self) -> None:
        text = read(CLIENT)
        self.assertIn(
            "legacy_carrier",
            text,
            "ebbtop-core/src/client.rs must carry the legacy_carrier "
            "fallback path the overlap rule requires",
        )


class PreflightTablePresenceTests(unittest.TestCase):
    """The GUI preflight table the checklist promises is in the source."""

    def test_the_min_agent_table_is_present(self) -> None:
        text = read(VERSION)
        self.assertIn(
            "min_agent_for_client",
            text,
            "crates/ebbtop-gui/src/version.rs must carry the "
            "min_agent_for_client preflight table",
        )


if __name__ == "__main__":
    unittest.main()
