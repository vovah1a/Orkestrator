#!/bin/busybox sh
set -eu
bb=/bin/busybox
if [ "$#" -eq 0 ]; then
    # bubblewrap needs a root mount on which pivot_root is supported.
    $bb mount -t tmpfs tmpfs /newroot
    $bb cp -a /guest/. /newroot/
    exec $bb switch_root /newroot /init test
fi

$bb mount -t devtmpfs devtmpfs /dev
exec </dev/console >/dev/console 2>&1
trap 'echo "linux61 guest exit=$?"; /bin/busybox poweroff -f' EXIT
$bb mount -t proc proc /proc
$bb mount -t sysfs sysfs /sys
trace=/sys/kernel/tracing
$bb mount -t tracefs tracefs "$trace"
$bb chmod 1777 /tmp
$bb chown 1000:1000 /home/test
export PATH=/usr/bin:/bin HOME=/home/test ORKESTRATOR_REQUIRE_ISOLATION=1

$bb uname -a
bwrap --version
echo mono > "$trace/trace_clock"
echo 'comm == "bwrap" && (sig == 9 || sig == 15 || sig == 19)' > "$trace/events/signal/signal_generate/filter"
echo 1 > "$trace/events/signal/signal_generate/enable"
echo 'comm == "bwrap"' > "$trace/events/sched/sched_process_exit/filter"
echo 1 > "$trace/events/sched/sched_process_exit/enable"
echo 1 > "$trace/tracing_on"
rc=0
/usr/bin/setpriv --reuid 1000 --regid 1000 --clear-groups /runner \
    execution::cancellation_latency::linux61_bubblewrap_cancellation \
    --exact --ignored --nocapture --test-threads=1 || rc=$?
echo 0 > "$trace/tracing_on"
echo TRACE_BEGIN
$bb cat "$trace/trace"
echo TRACE_END
exit "$rc"
