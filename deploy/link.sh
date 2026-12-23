#!/bin/sh
# Connect this server to the Hawk suite's Linode over WireGuard, so Caddy there
# serves it at logs.<domain>. install.sh installs this as hawk-log-server-link.
#
#   sudo hawk-log-server-link              set up the link, or show its status
#   sudo hawk-log-server-link --new-keys   replace both ends' keys
#
# The Linode's end is the suite's hawk-log-server-link container. This makes a key pair
# for each end, writes /etc/wireguard/hawk-log-server.conf, starts the link and prints
# the two values the suite's Deploy needs. The Linode's private key is printed
# once and not kept here. The link dials logs.<domain>, from HAWK_LOG_PUBLIC_URL,
# and accepts only TCP 8750 and 9494 from the Linode.
set -eu

serve_env=/etc/hawk-log-server/serve.env
conf=/etc/wireguard/hawk-log-server.conf
unit=wg-quick@hawk-log-server

die() { echo "$*" >&2; exit 1; }
[ "$(id -u)" = 0 ] || die "Run this as root, for example with sudo."
command -v wg-quick >/dev/null && command -v iptables >/dev/null ||
    die "Install WireGuard and iptables first: apt install wireguard-tools iptables"

case ${1:-} in
    "") new=false ;;
    --new-keys) new=true ;;
    *) die "Usage: hawk-log-server-link [--new-keys]" ;;
esac

status() {
    echo "This server's public key, the suite's HAWK_LOG_WG_PEER variable:"
    echo "  $(awk '$1 == "PrivateKey" {print $3}' "$conf" | wg pubkey)"
    handshake=$(wg show hawk-log-server latest-handshakes 2>/dev/null | awk '{print $2}')
    if [ -z "$handshake" ]; then
        echo "The link isn't running. Start it with: systemctl enable --now $unit"
    elif [ "$handshake" = 0 ]; then
        echo "No handshake with the Linode yet. Check that the suite's Deploy has run with both values,"
        echo "and that UDP 51820 reaches the Linode."
    else
        echo "Connected: last handshake with the Linode $(($(date +%s) - handshake)) seconds ago."
    fi
}

if [ -e "$conf" ] && [ "$new" = false ]; then
    status
    exit 0
fi

url=$(sed -n 's/^HAWK_LOG_PUBLIC_URL=//p' "$serve_env" 2>/dev/null | tail -n 1)
host=${url#https://}
host=${host%%/*}
host=${host%%:*}
case $url in
    https://*.example.org*|"") host= ;;
    https://*) ;;
    *) host= ;;
esac
[ -n "$host" ] || die "Set HAWK_LOG_PUBLIC_URL in $serve_env to https://logs.<domain> first."
getent hosts "$host" >/dev/null ||
    die "$host doesn't resolve. Add its DNS record, pointing at the Linode, then run this again."

umask 077
here=$(wg genkey)
linode=$(wg genkey)
cat >"$conf.new" <<EOF
# Written by hawk-log-server-link. The other end is the Hawk suite's hawk-log-server-link
# container on the Linode, which forwards Caddy's requests for $host.
[Interface]
Address = 10.88.0.2/32
PrivateKey = $here
# The Linode may reach the server, and nothing else here.
PostUp = iptables -A INPUT -i %i -p tcp --dport 8750 -j ACCEPT
PostUp = iptables -A INPUT -i %i -p tcp --dport 9494 -j ACCEPT
PostUp = iptables -A INPUT -i %i -j DROP
PostDown = iptables -D INPUT -i %i -p tcp --dport 8750 -j ACCEPT
PostDown = iptables -D INPUT -i %i -p tcp --dport 9494 -j ACCEPT
PostDown = iptables -D INPUT -i %i -j DROP

[Peer]
PublicKey = $(printf '%s\n' "$linode" | wg pubkey)
Endpoint = $host:51820
AllowedIPs = 10.88.0.1/32
PersistentKeepalive = 25
EOF
mv "$conf.new" "$conf"

systemctl enable --quiet "$unit"
if ! systemctl restart "$unit"; then
    rm -f "$conf"
    systemctl disable --quiet "$unit" 2>/dev/null || true
    echo "The link didn't start; see: journalctl -u $unit -n 30" >&2
    die "If it says \"Operation not supported\", run 'modprobe wireguard' on the Proxmox host, add wireguard to its /etc/modules, and try again."
fi

cat <<EOF
The link to $host is set up. In the suite's GitHub repository, under
Settings > Secrets and variables > Actions, add:

  Secret     HAWK_LOG_WG_PRIVATE_KEY   $linode
  Variable   HAWK_LOG_WG_PEER          $(printf '%s\n' "$here" | wg pubkey)

The secret isn't kept here, so copy it now. Then run the suite's Deploy.
Run hawk-log-server-link again to check the connection.
EOF
