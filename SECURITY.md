# Security and local access

PowerChord can change cooling, power settings and display modes. Run the desktop app as a regular user. Use [simulation](docs/GUIDE.md) to reproduce problems without hardware writes.

## Who may change what

The system daemon runs as root. Any local user can connect to its socket, and every request is checked:

| Caller | Settings | Snapshot |
| --- | --- | --- |
| Root, or the user the daemon runs as | All | Full |
| User with an active local session: has a seat, is not remote, not a login screen | All | Full. May stop only processes running entirely as themselves |
| Everybody else: SSH, background, switched away | None | Sensor values without process names, reasons or warnings |

- The answer comes from logind or elogind and applies to the user ID, not to one connection. An SSH session of a user who also has an active local session may change settings. If the answer fails or takes too long, the request is refused.
- Where neither logind nor elogind is installed, members of a `powerchord` group may change settings. PowerChord never creates that group, and it has no effect elsewhere.
- The same rules apply to both D-Bus names. Profile holds end when their owner disconnects, and about 10 s after the owner loses the active session. As in power-profiles-daemon, everyone on the bus can read the reason and application ID of a hold.
- A user who loses the active session during a display switch may still finish undoing that switch, and nothing else.
- The system configuration must be a regular file of at most 1 MiB, owned by root and writable by nobody else. A link to such a file is fine. Otherwise the daemon starts with defaults, says so, saves nothing and needs a restart once the file is repaired. A file that was unreadable at the start, that appeared later, or whose link target was missing is never overwritten.
- The runtime directory must belong to the daemon's user and be writable by nobody else. The record of changed GPU limits in it, `gpu-power-limits.json`, contains the GPU's unique ID and is readable only by that user. Leave the ID out of bug reports.
- A process is stopped only if it is the one the client was shown. The client must send the start time it was shown. This needs pidfd support, Linux 5.3 or later.
- Clients refuse a daemon that runs neither as root nor as themselves.

The [service unit](packaging/systemd/powerchordd.service) lists its sandbox settings and why some are absent. The process still runs as root with access to `/sys`, so treat a flaw in it as a flaw in a root service.

## What has not been established

The access rules are covered by tests with a private D-Bus and a simulated logind, and by code review. Nobody has done a penetration test. The sandbox has not been exercised on a running system with the NVIDIA driver.

## Reporting a vulnerability

If GitHub offers **Report a vulnerability** in the repository's Security tab, use it for private disclosure. Otherwise, open a public issue requesting a private contact channel without sharing sensitive details. Include the affected commit, backend, privilege level and impact in the private report. Redact secrets, serial numbers, process lists and personal paths.
