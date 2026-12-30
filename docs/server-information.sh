#!/bin/sh
# What the server information panel of Dustterm runs on a Linux server, over SSH, as your user.
#
# It only reads: no sudo, no files written, nothing installed. The lines "===DUSTTERM_SI_...==="
# separate the answers. Dustterm sends the parts that are due, not everything each time, and stops
# when the panel is closed.
#
# This file is for reading; the program has its own copy in
# crates/infrastructure/src/operations/server_info/probes.rs, and a test checks that both are equal.
# You can also run it yourself: sh server-information.sh

# Which system is it? Only Linux is supported; anything else ends here.
_k_os=$(uname -s 2>/dev/null || true)
printf '===DUSTTERM_SI_OS===\n%s\n' "$_k_os"
case "$_k_os" in
  [Ll][Ii][Nn][Uu][Xx]) ;;
  *) exit 0 ;;
esac

# Name, architecture, kernel, distribution and processor. Every 5 minutes.
printf '\n===DUSTTERM_SI_IDENTITY===\n'
printf 'os='; uname -s 2>/dev/null || true
printf '\narchitecture='; uname -m 2>/dev/null || true
printf '\nkernel='; uname -r 2>/dev/null || true
printf '\ndistribution='; if [ -r /etc/os-release ]; then sed -n 's/^PRETTY_NAME=//p' /etc/os-release | head -n 1; fi
printf '\n'
printf '\n===DUSTTERM_SI_HOSTNAME===\n'
hostname 2>/dev/null || cat /proc/sys/kernel/hostname 2>/dev/null || true
printf '\n===DUSTTERM_SI_CPUINFO===\n'
grep -m1 -E '^(model name|cpu model|Hardware|Processor)[[:space:]]*:' /proc/cpuinfo 2>/dev/null || if [ -r /proc/device-tree/model ]; then printf 'Hardware: '; tr -d '\000' </proc/device-tree/model; fi

# Load, memory, processor and network. By default every 3 seconds.
printf '\n===DUSTTERM_SI_LOADAVG===\n'
cat /proc/loadavg 2>/dev/null
_k_rc=$?
printf '\n===DUSTTERM_SI_LOADAVG_RC===\n%s\n' "$_k_rc"
printf '\n===DUSTTERM_SI_MEMINFO===\n'
cat /proc/meminfo 2>/dev/null
_k_rc=$?
printf '\n===DUSTTERM_SI_MEMINFO_RC===\n%s\n' "$_k_rc"
printf '\n===DUSTTERM_SI_UPTIME_BEFORE===\n'
cat /proc/uptime 2>/dev/null || true
printf '\n===DUSTTERM_SI_STAT_BEFORE===\n'
cat /proc/stat 2>/dev/null
_k_rc=$?
printf '\n===DUSTTERM_SI_STAT_BEFORE_RC===\n%s\n' "$_k_rc"
printf '\n===DUSTTERM_SI_NET_DEV_BEFORE===\n'
cat /proc/net/dev 2>/dev/null
_k_rc=$?
printf '\n===DUSTTERM_SI_NET_DEV_BEFORE_RC===\n%s\n' "$_k_rc"

# The first time two readings are needed to count the use of the processor. Later the previous
# reading is enough, so this pause and the second reading are left out.
sleep 0.2 2>/dev/null || sleep 1
printf '\n===DUSTTERM_SI_UPTIME_AFTER===\n'
cat /proc/uptime 2>/dev/null || true
printf '\n===DUSTTERM_SI_STAT_AFTER===\n'
cat /proc/stat 2>/dev/null
_k_rc=$?
printf '\n===DUSTTERM_SI_STAT_AFTER_RC===\n%s\n' "$_k_rc"
printf '\n===DUSTTERM_SI_NET_DEV_AFTER===\n'
cat /proc/net/dev 2>/dev/null
_k_rc=$?
printf '\n===DUSTTERM_SI_NET_DEV_AFTER_RC===\n%s\n' "$_k_rc"

# Programs that could wait for a device get at most 4 seconds.
_k_to=
if timeout -k 1 1 true >/dev/null 2>&1; then _k_to="timeout -k 1 4"; elif timeout 1 true >/dev/null 2>&1; then _k_to="timeout 4"; fi
_k_run() { $_k_to "$@"; }

# Disks. Every 15 seconds, as everything below. If a network disk does not answer, only the local
# ones are read.
printf '\n===DUSTTERM_SI_DISKS===\n'
_k_run df -Pk 2>/dev/null
_k_rc=$?
case $_k_rc in 124 | 137) _k_run df -Pkl 2>/dev/null; _k_rc=$? ;; esac
printf '\n===DUSTTERM_SI_DISKS_RC===\n%s\n' "$_k_rc"

# Processes: number, state, use of the processor and memory, name; never the arguments. The ps of
# BusyBox (OpenWrt, Alpine) cannot choose columns, so awk then counts the same from /proc.
printf '\n===DUSTTERM_SI_PROCESSES===\n'
ps -eo pid=,stat=,%cpu=,%mem=,rss=,comm= 2>/dev/null ||
cat /proc/uptime /proc/meminfo /proc/[0-9]*/status /proc/[0-9]*/stat 2>/dev/null | awk '
NR == 1 { up = $1 }
$1 == "MemTotal:" { total = $2 }
$1 == "Pid:" { pid = $2 }
$1 == "VmRSS:" { rss[pid] = $2 }
/^[0-9]+ \(.*\) / {
  match($0, /\(.*\) /)
  name = substr($0, RSTART + 1, RLENGTH - 3)
  split(substr($0, RSTART + RLENGTH), f, " ")
  age = up - f[20] / 100
  printf "%d %s %.1f %.1f %d %s\n", $1, f[1], (age > 0 ? (f[12] + f[13]) / age : 0), (total ? 100 * rss[$1] / total : 0), rss[$1], name
}'
_k_rc=$?
printf '\n===DUSTTERM_SI_PROCESSES_RC===\n%s\n' "$_k_rc"

# Graphics cards and NPUs, if their programs are there.
if command -v nvidia-smi >/dev/null 2>&1; then
  _k_nv=$(_k_run nvidia-smi --query-gpu=name,driver_version,memory.total,memory.used,utilization.gpu,temperature.gpu,power.draw --format=csv,noheader,nounits 2>/dev/null)
  _k_nv_rc=$?
else
  _k_nv=""
  _k_nv_rc=127
fi
printf '\n===DUSTTERM_SI_GPU_NVIDIA===\n%s\n===DUSTTERM_SI_GPU_NVIDIA_RC===\n%s\n' "$_k_nv" "$_k_nv_rc"
if [ "$_k_nv_rc" -ne 0 ] || [ -z "$_k_nv" ]; then
  printf '\n===DUSTTERM_SI_GPU_LSPCI===\n'
  if command -v lspci >/dev/null 2>&1; then _k_run lspci 2>/dev/null; _k_lspci_rc=$?; else _k_lspci_rc=127; fi
  printf '\n===DUSTTERM_SI_GPU_LSPCI_RC===\n%s\n' "$_k_lspci_rc"
fi
printf '\n===DUSTTERM_SI_NPU===\n'
if command -v npu-smi >/dev/null 2>&1; then _k_run npu-smi info 2>/dev/null; _k_npu_rc=$?; else _k_npu_rc=127; fi
printf '\n===DUSTTERM_SI_NPU_RC===\n%s\n' "$_k_npu_rc"

exit 0
