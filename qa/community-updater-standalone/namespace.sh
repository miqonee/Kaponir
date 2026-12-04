#!/bin/bash
# Called only by the checked QA workflow inside unshare; never run it on a user host.
set -Eeuo pipefail
umask 077
stage=namespace
trap 'rc=$?; if (( rc != 0 )); then printf "QA_CHILD_FAIL %s\n" "$stage"; fi' EXIT
[[ $# == 6 && "$(id -u)" == 0 ]]
payload=$1
qa_id=$2
host_net=$3
host_mnt=$4
host_pid=$5
toolchain=$6
[[ "$qa_id" == 61234 && "$toolchain" == 1.100.1-x86_64-unknown-linux-gnu ]]
[[ "$host_net" =~ ^net:\[[0-9]+\]$ && "$host_mnt" =~ ^mnt:\[[0-9]+\]$ && "$host_pid" =~ ^pid:\[[0-9]+\]$ ]]
[[ "$(readlink /proc/self/ns/net)" != "$host_net" &&
   "$(readlink /proc/self/ns/mnt)" != "$host_mnt" &&
   "$(readlink /proc/self/ns/pid)" != "$host_pid" ]]
[[ "$payload" == /home/*/work/*/kapqa.*/payload && "$(realpath -e "$payload")" == "$payload" &&
   -f "$payload/source-commit" && ! -L "$payload/source-commit" ]]
# A container-started job is unsupported. Do not mask an existing marker.
[[ ! -e /.dockerenv && ! -L /.dockerenv && ! -e /run/.containerenv && ! -L /run/.containerenv &&
   ! -v KAPONIR_IN_CONTAINER ]]

# Do not leave an open working-directory reference into the masked runner HOME.
cd /
/usr/bin/mount -n --make-rprivate /
/usr/sbin/ip link set dev lo up
/usr/sbin/ip -j link show | /usr/bin/python3 -I -B -c \
  'import json,sys; assert [d["ifname"] for d in json.load(sys.stdin)]==["lo"]'
test -z "$(/usr/sbin/ip route show default)"
test -z "$(/usr/sbin/ip -6 route show default)"

# Mounts below exist only in this private sibling of the runner's mount namespace.
# The kernel discards all mounts on exit. No host files, routes or host trust are edited.
# Stock Scratch::new must find a normal root-owned, sticky, executable /tmp.
/usr/bin/mount -n -t tmpfs -o mode=1777,size=768m,nodev,nosuid,exec tmpfs /tmp
mkdir /tmp/kpn-control
chmod 0700 /tmp/kpn-control
mkdir /tmp/kpn-control/payload
# Root-owned private alias for preloaded data before hiding the host HOME.
/usr/bin/mount -n --bind "$payload" /tmp/kpn-control/payload
# Only cache/work paths stay writable by the test UID. Code and its identity
# stay root-owned; the test process cannot replace their bind mountpoints.
[[ -d /tmp/kpn-control/payload/source && -d /tmp/kpn-control/payload/qa &&
   -d /tmp/kpn-control/payload/cargo && -d /tmp/kpn-control/payload/rustup ]]
chown "$qa_id:$qa_id" /tmp/kpn-control/payload
chown -hR "$qa_id:$qa_id" /tmp/kpn-control/payload/cargo
chown -hR 0:0 /tmp/kpn-control/payload/{source,qa,rustup,source-commit}
chmod -R a+rX /tmp/kpn-control/payload/{source,qa,rustup}
chmod 0444 /tmp/kpn-control/payload/source-commit
chmod 0700 /tmp/kpn-control/payload
/usr/bin/mount -n -t tmpfs -o mode=0755,size=16m,nodev,nosuid tmpfs /home
mkdir /home/qa
/usr/bin/mount -n --bind /tmp/kpn-control/payload /home/qa
for immutable in /home/qa/source /home/qa/qa /home/qa/rustup /home/qa/source-commit; do
  /usr/bin/mount -n --bind "$immutable" "$immutable"
  /usr/bin/mount -n -o remount,bind,ro "$immutable"
  /usr/bin/findmnt -rn -o VFS-OPTIONS -T "$immutable" | grep -Eq '(^|,)ro(,|$)'
done
/usr/bin/mount -n -t tmpfs -o mode=0755,size=32m,nodev,nosuid tmpfs /run
[[ -d /var/tmp && ! -L /var/tmp ]]
/usr/bin/mount -n -t tmpfs -o mode=1777,size=64m,nodev,nosuid,noexec tmpfs /var/tmp
# Replace host /dev entirely. Preserve only the minimal ordinary kernel devices
# required by this test; no runner socket, TTY, KVM or Docker device is inherited.
mkdir /tmp/kpn-control/devices
for node in null zero random urandom full; do
  [[ -c "/dev/$node" && ! -L "/dev/$node" ]]
  touch "/tmp/kpn-control/devices/$node"
  /usr/bin/mount -n --bind "/dev/$node" "/tmp/kpn-control/devices/$node"
done
/usr/bin/mount -n -t tmpfs -o mode=0755,size=4m,nosuid,noexec tmpfs /dev
for node in null zero random urandom full; do
  touch "/dev/$node"
  /usr/bin/mount -n --bind "/tmp/kpn-control/devices/$node" "/dev/$node"
done
ln -s /proc/self/fd /dev/fd
ln -s /proc/self/fd/0 /dev/stdin
ln -s /proc/self/fd/1 /dev/stdout
ln -s /proc/self/fd/2 /dev/stderr
mkdir /dev/shm
/usr/bin/mount -n -t tmpfs -o mode=1777,size=64m,nodev,nosuid,noexec tmpfs /dev/shm
[[ ! -e /var/run/docker.sock && ! -e /run/docker.sock && ! -e /home/runner && ! -e /run/.containerenv ]]
printf '%s\n' \
  '127.0.0.1 localhost api.github.com github.com release-assets.githubusercontent.com' \
  '::1 localhost ip6-localhost' >/tmp/kpn-control/hosts
printf '%s\n' 'hosts: files' 'passwd: files' 'group: files' >/tmp/kpn-control/nsswitch
/usr/bin/mount -n --bind /tmp/kpn-control/hosts /etc/hosts
/usr/bin/mount -n -o remount,bind,ro /etc/hosts
/usr/bin/mount -n --bind /tmp/kpn-control/nsswitch /etc/nsswitch.conf
/usr/bin/mount -n -o remount,bind,ro /etc/nsswitch.conf
[[ "$(stat -c '%u:%a' /tmp)" == "0:1777" ]]
# Port 443 is available to the disposable uid only in this net namespace.
if (( $(/usr/sbin/sysctl -n net.ipv4.ip_unprivileged_port_start) > 443 )); then
  /usr/sbin/sysctl -qw net.ipv4.ip_unprivileged_port_start=443
fi
(( $(/usr/sbin/sysctl -n net.ipv4.ip_unprivileged_port_start) <= 443 ))
# Every visible, non-scratch mount must be VFS read-only. This is a private
# mount namespace from the checked unshare; never remount a superblock.
# Includes real hosted-VM extras such as /boot/efi and /mnt when present.
# An unsupported remount or an ambiguous visible path fails this one-shot.
/usr/bin/python3 -I -B -c '
import os, re, subprocess as sub
from pathlib import Path
scratch={"/tmp","/var/tmp","/home","/home/qa","/run","/dev","/dev/shm","/tmp/kpn-control/payload"}
for d in ("null","zero","random","urandom","full"):
    scratch.add("/dev/"+d)
    scratch.add("/tmp/kpn-control/devices/"+d)
masks=("/tmp","/var/tmp","/home","/run","/dev")
def under_mask(p):
    return any(p.startswith(d + "/") for d in masks)
def visible_rw():
    found=[]
    for line in Path("/proc/self/mountinfo").read_text().splitlines():
        f=line.split()
        assert len(f)>6 and f[0].isdigit()
        if "rw" not in f[5].split(","):
            continue
        p=re.sub(r"\\([0-7]{3})",lambda m:chr(int(m[1],8)),f[4])
        assert p.startswith("/") and not any(c in p for c in ("\n","\r","\0"))
        if p in scratch:
            continue
        if not Path(p).exists():
            assert under_mask(p)
            continue
        assert os.path.realpath(p)==p
        value=sub.check_output(["/usr/bin/findmnt","-rn","-o","ID","-T",p],text=True).strip()
        assert value.isdigit()
        if value!=f[0]:
            assert under_mask(p)
            continue
        found.append(p)
    return found
for dest in sorted(visible_rw(),key=lambda p:len(Path(p).parts),reverse=True):
    sub.run(["/usr/bin/mount","-n","-o","remount,bind,ro","--",dest],check=True)
    flags=sub.check_output(["/usr/bin/findmnt","-rn","-o","VFS-OPTIONS","-T",dest],text=True).strip()
    assert "ro" in flags.split(",")
assert not visible_rw()
'

qa=/home/qa/qa/community-updater-standalone/qa.py
uid_mode=( /usr/bin/setpriv --reuid "$qa_id" --regid "$qa_id" --clear-groups
           --bounding-set=-all --inh-caps=-all --ambient-caps=-all --no-new-privs )
run_qa() {
  "${uid_mode[@]}" /usr/bin/env -i HOME=/home/qa USER=kpn-qa LOGNAME=kpn-qa PATH=/home/qa/rustup/toolchains/"$toolchain"/bin:/usr/bin:/bin \
    LANG=C.UTF-8 LC_ALL=C.UTF-8 CARGO_NET_OFFLINE=true CARGO_HOME=/home/qa/cargo RUSTUP_HOME=/home/qa/rustup \
    CARGO_TARGET_DIR=/home/qa/target \
    QA_EXPECTED_UID="$qa_id" QA_HOST_NET="$host_net" QA_HOST_MNT="$host_mnt" QA_HOST_PID="$host_pid" \
    /usr/bin/python3 -B "$qa" "$@"
}
cd /home/qa
stage=tls
run_qa bootstrap-tls
# This is a namespace-only bind-mounted public trust bundle, not an environment override.
ca=/home/qa/fixture-base/qa-tls/ca.crt
[[ -f "$ca" && ! -L "$ca" && "$(stat -c '%u:%h' "$ca")" == "$qa_id:1" ]]
/usr/bin/mount -n --bind "$ca" /etc/ssl/certs/ca-certificates.crt
/usr/bin/mount -n -o remount,bind,ro /etc/ssl/certs/ca-certificates.crt
stage=namespace
run_qa run
