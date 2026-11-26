"""Check the Linux 6.1 guest's StopTask output against kernel timestamps."""

import re
import sys
from collections import defaultdict
from decimal import Decimal
from pathlib import Path
from statistics import median


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def check(console):
    output, begin, rest = console.partition("TRACE_BEGIN\n")
    trace, end, footer = rest.partition("TRACE_END\n")
    require(begin and end and "linux61 guest exit=0" in footer.splitlines(), "guest failed or trace incomplete")
    require("1 passed; 0 failed" in output and re.search(r"kernel=6\.1\.\S+ seccomp=0\b", output),
            "missing successful test on unfiltered Linux 6.1")
    counts = re.search(r"entries-in-buffer/entries-written: (\d+)/(\d+)", trace)
    require(counts and counts[1] == counts[2], "missing or overwritten kernel trace")

    for phase in ("starting", "running", "starting-stalled", "running-stalled"):
        samples = re.findall(rf"stop_latency phase={phase} trial=(\d+) ms=(\d+\.\d+)", output)
        require([n for n, _ in samples] == list("12345"), f"{phase}: expected five measured trials")
        elapsed = [Decimal(ms) for _, ms in samples]
        if not phase.endswith("-stalled"):
            require(median(elapsed) < 100 and max(elapsed) < 500, f"{phase}: slow StopTask {elapsed}")
        print(f"{phase}: StopTask median {median(elapsed)} ms, range {min(elapsed)}–{max(elapsed)} ms")

    # Include attempts that missed the startup window and were retried. Match
    # by both PIDs so signals to helpers or from bubblewrap itself cannot pass.
    monitors = re.findall(r"stop_monitor phase=(\S+) supervisor=(\d+) monitor=(\d+)", output)
    for phase in ("starting-stalled", "running-stalled"):
        require(sum(p == phase for p, _, _ in monitors) >= 5, f"{phase}: missing monitor PIDs")
    signals = defaultdict(list)
    for sender, stamp, sig, pid in re.findall(
        r"-(\d+)\s+\[\d+\]\s+\S+\s+(\d+\.\d+): signal_generate: sig=(\d+) "
        r"errno=0 code=0 comm=bwrap pid=(\d+) grp=1 res=0\b", trace
    ):
        signals[pid].append((sender, int(sig), Decimal(stamp)))
    exits = {pid: Decimal(stamp) for stamp, pid in re.findall(
        r"(\d+\.\d+): sched_process_exit: comm=bwrap pid=(\d+)\b", trace
    )}
    stopped = {pid for pid, events in signals.items() if any(sig == 19 for _, sig, _ in events)}
    require(len(monitors) == len(stopped) and {pid for _, _, pid in monitors} == stopped,
            "test and kernel disagree about the set of stopped monitors")

    for phase, supervisor, pid in monitors:
        events = signals[pid]
        stop = [ts for _, sig, ts in events if sig == 19]
        term = [ts for sender, sig, ts in events if sig == 15 and sender == supervisor]
        kill = [(sender, ts) for sender, sig, ts in events if sig == 9]
        require(len(stop) == len(term) == len(kill) == 1 and kill[0][0] == supervisor,
                f"{phase} PID {pid}: expected SIGSTOP and supervisor SIGTERM/SIGKILL, got {events}")
        killed = kill[0][1]
        require(pid in exits and stop[0] <= term[0] <= killed <= exits[pid],
                f"{phase} PID {pid}: invalid signal/exit order")
        delay = (killed - term[0]) * 1000
        require(delay >= 500, f"{phase} PID {pid}: early SIGKILL at {delay} ms")
        print(f"{phase} PID {pid}: SIGTERM to SIGKILL {delay:.3f} ms")


if __name__ == "__main__":
    check(Path(sys.argv[1]).read_text())
