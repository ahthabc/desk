#!/bin/sh
# 仅在 test-nat.sh 创建的一次性断网容器里运行。两个独立网关各自维护 UDP 映射。
set -eu
if [ ! -f /.dockerenv ] || [ "$(ls /sys/class/net)" != lo ]; then
  echo 'run via test-nat.sh in an isolated Docker network namespace' >&2
  exit 1
fi
ip link add wan type bridge
ip addr add 192.0.2.1/24 dev wan
ip link set wan up

setup_nat() {
  peer=$1
  index=$2
  gw=gw$index
  ip netns add "$peer"
  ip netns add "$gw"
  ip -n "$peer" link set lo up
  ip -n "$gw" link set lo up
  ip link add "port$index" type veth peer name uplink netns "$gw"
  ip link set "port$index" master wan up
  ip -n "$gw" addr add "192.0.2.$index/24" dev uplink
  ip -n "$gw" link set uplink up
  ip -n "$gw" link add lan type veth peer name eth0 netns "$peer"
  ip -n "$gw" addr add "10.$index.0.1/24" dev lan
  ip -n "$gw" link set lan up
  ip -n "$peer" addr add "10.$index.0.2/24" dev eth0
  ip -n "$peer" link set eth0 up
  ip -n "$peer" route add default via "10.$index.0.1"

  # 网关没有去往对端私网的路由。每个公网地址只对应一台测试机，SNAT 保持源端口。
  if [ "$(ip netns exec "$gw" cat /proc/sys/net/ipv4/ip_forward)" != 1 ]; then
    echo "network namespace $gw requires IPv4 forwarding" >&2
    exit 1
  fi
  ip netns exec "$gw" iptables -P FORWARD DROP
  ip netns exec "$gw" iptables -A FORWARD -i lan -o uplink -d 192.0.2.0/24 -j ACCEPT
  ip netns exec "$gw" iptables -A FORWARD -i uplink -o lan -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT
  ip netns exec "$gw" iptables -A INPUT -i uplink -p udp -j DROP
  ip netns exec "$gw" iptables -t nat -A POSTROUTING -o uplink -j SNAT --to-source "192.0.2.$index"
}

setup_nat agent 2
setup_nat controller 3
export DESK_NAT=1
/lab/desk-smoke --net direct /lab/desk-server /lab/peer

# 仅阻断两个公网映射之间的 UDP，保留去往 192.0.2.1 的 WSS、回显和中继。
ip netns exec gw2 iptables -I FORWARD -i lan -d 192.0.2.3 -p udp -j DROP
ip netns exec gw3 iptables -I FORWARD -i lan -d 192.0.2.2 -p udp -j DROP
/lab/desk-smoke --net relay /lab/desk-server /lab/peer

# 避免跳过打洞、直接使用中继也通过本用例。
for gw in gw2 gw3; do
  if ! ip netns exec "$gw" iptables -nvxL FORWARD 1 | awk '$1 > 0 && $3 == "DROP" { hit=1 } END { exit !hit }'; then
    echo "no direct UDP attempt blocked on $gw" >&2
    exit 1
  fi
done
