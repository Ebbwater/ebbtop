# EbbTop 0.4.2

Stricter host setup, plainer network guidance, and a Linux agent unit that
stops blocking its own measurements.

- **Save accepts only what Test actually tested.** Adding a host and the
  Settings connection fields now share one set of rules. If you edit the name,
  address or token after a green Test, Save locks until you test the new
  values. A Test result that finishes after you have moved on is discarded
  instead of being announced for a host you are no longer looking at. (#59)
- **Existing credentials survive upgrades.** A saved token is still read back
  on launch, and a blank Save on the Connection tab no longer puts it at risk.
  (#59)
- **The network warning sits where the credential goes.** Pairing and manual
  token entry now say plainly that the transport is unencrypted, so the agent
  belongs on a tailnet, VPN or similarly trusted network, not a shared LAN.
  The wording is localized like the rest of the connection screens. (#60)
- **Workload totals say what they sum.** The Workloads roll-up is labelled as
  a sum of process RSS, so the number is not mistaken for unique memory. (#58)
- **Clicking a workload name filters to its processes.** Row-name clicks in
  Workloads now open the process table filtered to that workload. (#53)
- **The Linux agent unit stops blocking podman and /proc.** The packaged
  service no longer sets ProtectHostname, which had put the agent in a
  private user namespace where `podman ps` failed and per-process I/O
  counters were unreadable. Container names now come from podman directly on
  affected hosts. (#67)
- **Per-process I/O rates, as a diagnostic.** The agent can sample per-process
  read and write rates with `--io-sample`. A rate is unavailable, never zero,
  when a counter cannot be read. This is a local diagnostic only; rates are
  not sent over the wire yet. (#57)
- **Store package keeps its license bytes.** The publish checkout no longer
  alters the license file in the Store package. (#52)

Agents: the unit change ships in the packaged service file, so update the
agent to pick it up with
`curl -fsSL https://github.com/Ebbwater/ebbtop/releases/latest/download/ebbtop-install.sh | bash -s -- --update`.
Older agents keep working with 0.4.2 clients, with the same tokens. There is
no wire change in this release.
