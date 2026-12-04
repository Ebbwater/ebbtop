# EbbTop 0.4.1

Container names, an agent for older Linux hosts, a simpler way to add a host,
and theme fixes.

- **Container names in Workloads.** Rootless podman containers now show their
  name instead of `libpod-<id>`, in the Workloads pane and the process table's
  Workload column, and both sort by the name you see. The agent reads names with
  `podman ps`, and falls back to a read-only open of podman's own database when
  the agent's hardened service blocks `podman ps`. It reads only the name,
  image and creation time. (#19)
- **The Linux agent installs on older hosts.** The x86-64 agent is now built
  against glibc 2.31, so it installs on Debian 11 and 12, Ubuntu 20.04 and
  22.04, and newer releases. Before, it needed glibc 2.39. GPU collection still
  works. (#23)
- **Add a host and its token in one place.** The Sources tab's add row has a
  Token field, so you add the host and its credential together. The Connection
  tab's token field opens once any source exists. If the credential store
  refuses the token, the app either keeps it for this session or says plainly
  that it was not stored. (#39)
- **Themes keep their colours.** Switching the OS between dark and light mode
  while EbbTop runs no longer resets the window to default colours. (#48)
- **Light theme graphs are easier to read.** Graph lines on the Light theme now
  darken toward the text colour, so they clear 3:1 against the page (they were
  2.4:1). Dark and High contrast are unchanged. (#49)
- **A broken theme file no longer takes your theme away.** If the theme you are
  using has its file broken and you press Reload, the app keeps that theme's
  last good colours and shows the error. At launch, a broken file still falls
  back to Dark.

Agents: container names and the older-glibc build are agent-side. Upgrade an
agent with
`curl -fsSL https://github.com/Ebbwater/ebbtop/releases/latest/download/ebbtop-install.sh | bash -s -- --update`.
Older agents keep working with 0.4.1 clients, with the same tokens: the client
does not ask an agent older than 0.4.1 for container names, so those workloads
keep their `libpod-<id>` label. The new
`get_container_labels` request is additive; there is no other wire change and
no new privilege.
