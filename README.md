Alexandria
==========

Alexandria is a command-line proxy and TUN client for Linux, FreeBSD,
and macOS. It is distributed under [MPL-2.0](LICENSE).

[Get a server](https://t.me/alexandriavpnbot)

Installing
----------

Install a release with the client, engines, and `config.conf`:

    curl -fsSL https://raw.githubusercontent.com/alexandria-proxy/alexandria-cli/master/sh/install.sh | sh

The installer preserves an existing configuration.

To build the client and fetch the engines for your platform:

    cargo build --locked --release
    bash sh/fetchcore.sh --platform linux-amd64 target/release

Use `amd64` or `arm64` with `linux`, `freebsd`, or `darwin`. Install the
client and engines together in a root-owned directory.
[sh/cores.json](sh/cores.json) lists engine versions and checksums.

[Xray-core](https://github.com/XTLS/Xray-core) (MPL-2.0) provides the proxy
and FreeBSD TUN backend. [sing-box](https://github.com/SagerNet/sing-box)
(GPL-3.0-or-later) provides TUN on Linux and macOS.

Using Alexandria
----------------

Run `alexandria-cli sub add URL` to add a subscription. Connect with
`alexandria-cli conn`, or add `-t` for TUN mode. The service is set up on
the first connection. For a list of commands, run `alexandria-cli -help`.

Configuration files are in `/etc/alexandria/` on Linux and
`/usr/local/etc/alexandria/` on FreeBSD and macOS. The user who installs
Alexandria can edit `config.conf` with a regular editor. Set `autostart=true`
in `config.conf` to connect automatically once the network is ready
after the service starts. FreeBSD TUN requires `net.fibs >= 2` at boot
and reserves FIB 1.

On Linux, `kill_switch=true` is the system service default. Install
`nftables` and `iproute2`, use cgroup v2, and add a subscription before starting the
service for the first time. Use `conn -t` for system-wide access.
`conn -p` allows only applications using the local proxy.
The `route` file enables direct connections in TUN mode. Supported Xray
profiles can also route explicitly matched traffic to a `freedom` outbound.
Both sets of rules apply while the VPN is down, including after `dconn` or
`svc off`. DNS uses the system resolver's upstream address, with `tun_dns`
as a fallback, and follows the routing rules.

The firewall service keeps routing direct traffic after the VPN service
stops. To disable the filter, set `kill_switch=false` and run
`alexandria-cli svc on`. Run the same command after upgrading an existing
installation to update the firewall service. Keep ruleset reloads from
flushing the filter table and disable flow offload. Protected TUN
connections require the generated TUN configuration. Linux kernel 5.17
or newer is required for marking Xray sockets.

Run `alexandria-cli uninstall` to remove the script installation, service,
and system data, including the configuration directory and subscriptions.
