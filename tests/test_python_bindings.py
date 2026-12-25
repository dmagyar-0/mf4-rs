"""What only the Python bindings do: converting times and arrays, and letting
other threads run.

Exits 0 (skip) if mf4_rs or numpy are not importable; the pandas checks are
left out without pandas.
"""

from __future__ import annotations

import datetime as dt
import os
import sys
import tempfile
import threading
import time

try:
    import numpy as np
    import mf4_rs
except ImportError as e:  # pragma: no cover
    print(f"SKIP: dependency missing ({e})")
    sys.exit(0)

START = 1_700_000_000
UTC = dt.timezone.utc


def write(path: str, times, start_ns: int = START * 10**9) -> None:
    w = mf4_rs.MdfWriter(path)
    w.init_mdf_file()
    w.set_start_time(start_ns)
    g = w.add_channel_group("G")
    w.add_time_channel(g, "T")
    w.add_int_channel(g, "K")
    w.start_data_block(g)
    w.write_columns(g, [times, np.arange(len(times), dtype=np.uint64)])
    w.finish_data_block(g)
    w.finalize()


def kept(path: str) -> list[int]:
    return [int(k) for k in mf4_rs.Mdf.from_file(path).values("K")]


def test_utc_bounds_are_exact(folder: str) -> None:
    src, out, ref = (os.path.join(folder, n) for n in ("utc.mf4", "cut.mf4", "ref.mf4"))
    write(src, np.arange(2000) * 1000 / 1e9)
    base = dt.datetime.fromtimestamp(START, UTC)
    zone = dt.timezone(dt.timedelta(hours=2))
    for k in range(0, 1900, 25):
        mf4_rs.cut_mdf_by_time(src, ref, k * 1000 / 1e9, (k + 5) * 1000 / 1e9)
        first, last = (base + dt.timedelta(microseconds=i) for i in (k, k + 5))
        naive = first.replace(tzinfo=None)
        for bounds in [
            (first, last),
            (first.isoformat(), last.isoformat()),
            (naive, last.astimezone(zone)),
        ]:
            mf4_rs.cut_mdf_by_utc(src, out, *bounds)
            assert kept(out) == kept(ref), (k, bounds)
    # An integer number of seconds is exact, also a numpy one.
    for second in (START, np.int64(START)):
        mf4_rs.cut_mdf_by_utc(src, out, second, START + 1)
        assert len(kept(out)) == 2000
    try:
        import pandas as pd
    except ImportError:
        return
    write(src, np.arange(2000) * 100 / 1e9)
    first = pd.Timestamp(START * 10**9 + 300, tz="UTC")
    mf4_rs.cut_mdf_by_utc(src, out, first, first + pd.Timedelta(400, "ns"))
    assert kept(out) == [3, 4, 5, 6, 7]


def test_arrays_with_a_step(folder: str) -> None:
    path = os.path.join(folder, "step.mf4")
    table = np.arange(12.0).reshape(6, 2)
    for times in (table[:, 1], np.arange(6.0)[::-1], np.arange(12.0)[::2]):
        write(path, times)
        assert mf4_rs.Mdf.from_file(path).values("T").tolist() == times.tolist()


def test_other_threads_run_during_long_calls(folder: str) -> None:
    src, out = os.path.join(folder, "big.mf4"), os.path.join(folder, "big_out.mf4")
    write(src, np.arange(12_000_000) * 1e-3)
    ticks: list[float] = []
    stop = threading.Event()

    def tick() -> None:
        while not stop.is_set():
            ticks.append(time.perf_counter())
            time.sleep(0.001)

    thread = threading.Thread(target=tick)
    thread.start()
    try:
        for call in (
            lambda: mf4_rs.cut_mdf_by_time(src, out, 0.0, 1e9),
            lambda: mf4_rs.cut_mdf_by_utc(src, out, START, START + 10**6),
            lambda: mf4_rs.merge_files(out, src, src),
        ):
            begin = time.perf_counter()
            call()
            end = time.perf_counter()
            during = [begin, *(t for t in ticks if begin < t < end), end]
            stall = max(b - a for a, b in zip(during, during[1:]))
            assert stall < 0.8 * (end - begin), (stall, end - begin)
    finally:
        stop.set()
        thread.join()


def main() -> int:
    with tempfile.TemporaryDirectory() as folder:
        for name, test in list(globals().items()):
            if name.startswith("test_"):
                test(folder)
                print(f"ok {name}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
