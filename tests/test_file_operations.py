"""``cut_mdf_by_time``, ``merge_files`` and ``to_column_oriented`` checked
against asammdf.

The sources are written by asammdf. Each output must read the same in asammdf
and in mf4_rs, and equal what asammdf's own ``cut`` / ``concatenate`` produce.

Exits 0 (skip) if mf4_rs, asammdf or numpy are not importable.
"""

from __future__ import annotations

import os
import shutil
import sys
import tempfile
import warnings
from datetime import datetime, timedelta, timezone

try:
    import numpy as np
    import mf4_rs
    from asammdf import MDF, Signal
except ImportError as e:  # pragma: no cover
    print(f"SKIP: dependency missing ({e})")
    sys.exit(0)

warnings.simplefilter("ignore")

N = 30_000
CHANNELS = ("Speed", "Torque", "Gear", "Label")
START = datetime(2026, 1, 2, 3, 4, 5, tzinfo=timezone.utc)


def build(path: str, first: float = 0.0, n: int = N, compression: int = 0,
          later_by: float = 0.0) -> None:
    t = first + np.arange(n) * 0.01
    k = np.arange(n)
    mdf = MDF(version="4.10")
    mdf.start_time = START + timedelta(seconds=later_by)
    mdf.append(
        [
            Signal(np.sin(t) * 100, t, name="Speed", unit="km/h", comment="vehicle speed"),
            Signal((k % 20_000).astype(np.int16), t, name="Torque",
                   conversion={"a": 0.5, "b": 10.0}),
            Signal((k % 6).astype(np.uint8), t, name="Gear"),
            Signal(np.array([f"lbl-{i % 37}".encode() for i in range(n)]), t, name="Label",
                   encoding="utf-8"),
        ],
        acq_name="Engine",
        comment="engine group",
    )
    mdf.save(path, overwrite=True, compression=compression)
    mdf.close()


def asammdf_read(mdf: MDF, name: str):
    s = mdf.get(name)
    values = s.samples
    if values.dtype.kind == "S":
        values = np.array([v.rstrip(b"\0").decode() for v in values])
    return s.timestamps, values


def check(path: str, expected: dict, what: str) -> None:
    """Both libraries read ``expected`` (name -> (timestamps, values)) from ``path``."""
    ours = mf4_rs.Mdf.from_file(path)
    index = mf4_rs.MdfIndex.from_file(path)
    with MDF(path) as theirs:
        for name, (t, v) in expected.items():
            at, av = asammdf_read(theirs, name)
            np.testing.assert_array_equal(at, t, err_msg=f"{what}: asammdf time of {name}")
            np.testing.assert_array_equal(av, v, err_msg=f"{what}: asammdf {name}")
            for reader in (ours, index):
                if v.dtype.kind == "U":
                    s = reader.read(name)
                    assert list(s.values) == list(v), f"{what}: {name}"
                else:
                    np.testing.assert_array_equal(reader.values(name), v, err_msg=f"{what}: {name}")


def expect(mdf: MDF) -> dict:
    return {name: asammdf_read(mdf, name) for name in CHANNELS}


def test_matches_asammdf(d: str) -> None:
    a, b, out = (os.path.join(d, n) for n in ("a.mf4", "b.mf4", "out.mf4"))
    build(b, first=N * 0.01)
    for compression in (0, 1, 2):
        build(a, compression=compression)

        mf4_rs.cut_mdf_by_time(a, out, 50.0, 200.0)
        with MDF(a) as m:
            check(out, expect(m.cut(start=50.0, stop=200.0)), f"cut, compression {compression}")

        mf4_rs.merge_files(out, a, b)
        with MDF.concatenate([a, b], sync=False) as m:
            check(out, expect(m), f"merge, compression {compression}")

        mf4_rs.to_column_oriented(a, out)
        with MDF(a) as m:
            check(out, expect(m), f"column, compression {compression}")


def test_merge_shifts_times_like_asammdf(d: str) -> None:
    a, b, out = (os.path.join(d, n) for n in ("a.mf4", "b.mf4", "out.mf4"))
    build(a)
    build(b, later_by=1000.5)
    with MDF.concatenate([a, b], sync=True) as m:
        expected = expect(m)
        assert expected["Speed"][0][N] == 1000.5
    for first, second in ((a, b), (b, a)):
        mf4_rs.merge_files(out, first, second)
        check(out, expected, "merge of a later recording")
        assert mf4_rs.Mdf.from_file(out).start_time_ns == int(START.timestamp()) * 10**9
        with MDF(out) as o:
            assert o.start_time == START


def test_unusual_channels(d: str) -> None:
    """Big-endian, invalid, odd-width, array and virtual time channels, whose
    records cut and merge copy without decoding them."""
    a, b, out = (os.path.join(d, n) for n in ("a.mf4", "b.mf4", "out.mf4"))
    n = 2000

    def write(path: str, first: float) -> None:
        t = first + np.arange(n) * 0.5
        k = np.arange(n)
        with MDF(version="4.10") as mdf:
            mdf.start_time = START
            mdf.append(
                [
                    Signal((k * 1.5).astype(">f8"), t, name="Big", comment="big endian"),
                    Signal((k * 7).astype(">u2"), t, name="BigInt"),
                    Signal(k.astype(np.int32), t, name="Holes", invalidation_bits=k % 7 == 3),
                    Signal((k % 32).astype(np.uint8), t, name="Bits", bit_count=5),
                    Signal(np.array([b"\xff\xfe%d" % (i % 9) for i in range(n)]), t, name="Bytes",
                           encoding="latin-1"),
                ],
                acq_name="Unusual",
                comment="kept",
            )
            mdf.append([Signal(np.arange(12.0 * n).reshape(n, 3, 4), t, name="Matrix")])
            mdf.save(path, overwrite=True)

    names = ("Big", "BigInt", "Holes", "Bits", "Bytes", "Matrix")

    def signals(mdf: MDF) -> dict:
        # Without `ignore_invalidation_bits`, asammdf drops the invalid samples.
        return {name: mdf.get(name) for name in names}

    write(a, 0.0)
    write(b, n * 0.5)
    mf4_rs.cut_mdf_by_time(a, out, 100.0, 600.0)
    with MDF(a) as m, MDF(out) as o:
        ours = signals(o)
        for name, s in signals(m).items():
            keep = (s.timestamps >= 100.0) & (s.timestamps <= 600.0)
            np.testing.assert_array_equal(ours[name].timestamps, s.timestamps[keep], err_msg=name)
            np.testing.assert_array_equal(ours[name].samples, s.samples[keep], err_msg=name)
            assert ours[name].comment == s.comment
        assert o.groups[0].channel_group.comment == m.groups[0].channel_group.comment
    mf4_rs.merge_files(out, a, b)
    with MDF(a) as m, MDF(b) as m2, MDF(out) as o:
        ours, first, second = signals(o), signals(m), signals(m2)
        for name in names:
            np.testing.assert_array_equal(
                ours[name].samples,
                np.concatenate([first[name].samples, second[name].samples]),
                err_msg=name,
            )
            np.testing.assert_array_equal(
                ours[name].timestamps,
                np.concatenate([first[name].timestamps, second[name].timestamps]),
                err_msg=name,
            )
        assert len(ours["Holes"].samples) < 2 * n
        assert len(o.groups) == len(m.groups)


def test_output_may_be_the_input(d: str) -> None:
    """Truncating the mapped input used to destroy it or kill the process."""
    src, other = os.path.join(d, "a.mf4"), os.path.join(d, "b.mf4")
    build(src)
    build(other, first=N * 0.01)
    operations = {
        "cut": lambda i, o: mf4_rs.cut_mdf_by_time(i, o, 50.0, 200.0),
        "merge": lambda i, o: mf4_rs.merge_files(o, i, other),
        "column": lambda i, o: mf4_rs.to_column_oriented(i, o),
    }
    for name, operation in operations.items():
        separate = os.path.join(d, "separate.mf4")
        operation(src, separate)
        with MDF(separate) as m:
            expected = expect(m)
        same, link = os.path.join(d, "same.mf4"), os.path.join(d, "link.mf4")
        shutil.copyfile(src, same)
        operation(same, same)
        check(same, expected, f"{name} onto its input")
        shutil.copyfile(src, same)
        if os.path.exists(link):
            os.remove(link)
        os.link(same, link)
        operation(same, link)
        check(link, expected, f"{name} onto a hard link of its input")


def main() -> int:
    failed = 0
    for test in [v for k, v in globals().items() if k.startswith("test_")]:
        with tempfile.TemporaryDirectory() as d:
            try:
                test(d)
                print(f"PASS {test.__name__}")
            except Exception as e:
                failed += 1
                print(f"FAIL {test.__name__}: {type(e).__name__}: {e}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
