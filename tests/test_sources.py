"""Signal / acquisition sources (``##SI`` blocks) written by asammdf.

asammdf writes a channel's ``Signal.source`` and a group's ``acq_source`` as
``##SI`` blocks. mf4-rs must report them — name, path, comment, type, bus
type — on ``ChannelInfo.source`` / ``GroupInfo.source`` identically through
``Mdf`` (file and bytes), ``MdfIndex.from_file``, a JSON index and
``MdfIndex.from_bytes``, in MDF 4.10 and 4.20 files, compressed or not; and
``cut_mdf_by_time``, ``merge_files`` and ``to_column_oriented`` keep them.

Exits 0 (skip) if mf4_rs, asammdf or numpy are not importable.
"""

from __future__ import annotations

import os
import sys
import tempfile
import warnings

try:
    import numpy as np
    import mf4_rs
    from asammdf import MDF, Signal
    from asammdf.blocks.source_utils import Source
except ImportError as e:  # pragma: no cover
    print(f"SKIP: dependency missing ({e})")
    sys.exit(0)

warnings.simplefilter("ignore")

# asammdf's numeric codes -> the contract's names.
ECU, BUS, TOOL = 1, 2, 4
CAN, LIN, NONE = 2, 3, 0
SOURCE_TYPES = {1: "ECU", 2: "BUS", 4: "TOOL"}
BUS_TYPES = {0: "NONE", 2: "CAN", 3: "LIN"}

SPEED = Source("Engine_ECU", "CAN1", "engine control unit", ECU, CAN)
DOOR = Source("Door_ECU", "LIN2", "door module", ECU, LIN)
LOGGER = Source("Logger", "XCP", "acquisition", TOOL, NONE)

EXPECTED = {"Speed": SPEED, "Rpm": SPEED, "Door": DOOR}


class Checker:
    def __init__(self) -> None:
        self.failures = 0

    def check(self, ok: bool, label: str) -> None:
        print(("PASS " if ok else "FAIL ") + label)
        if not ok:
            self.failures += 1


def same(info, source: Source) -> bool:
    return (
        info is not None
        and info.name == source.name
        and info.path == source.path
        and info.comment == source.comment
        and info.source_type == SOURCE_TYPES[source.source_type]
        and info.bus_type == BUS_TYPES[source.bus_type]
        and info.simulated is False
    )


def write_source_file(path: str, version: str, compression: int) -> None:
    t = np.arange(10, dtype=np.float64) * 0.1
    mdf = MDF(version=version)
    mdf.append(
        [
            Signal(t * 2, t, name="Speed", source=SPEED),
            Signal(t * 3, t, name="Rpm", source=SPEED),
            Signal(t * 4, t, name="Plain"),
        ],
        acq_name="Engine",
        acq_source=LOGGER,
    )
    mdf.append([Signal(t, t, name="Door", source=DOOR)], acq_name="Body")
    mdf.save(path, overwrite=True, compression=compression)
    mdf.close()


def readers(path: str):
    with open(path, "rb") as f:
        data = f.read()
    index = mf4_rs.MdfIndex.from_file(path)
    yield "Mdf.from_file", mf4_rs.Mdf.from_file(path)
    yield "Mdf.from_bytes", mf4_rs.Mdf.from_bytes(data)
    yield "MdfIndex.from_file", index
    yield "MdfIndex.from_json", mf4_rs.MdfIndex.from_json(index.to_json())
    yield "MdfIndex.from_bytes", mf4_rs.MdfIndex.from_bytes(data)


def check_sources(path: str, label: str, c: Checker, group_source: bool = True) -> None:
    for name, reader in readers(path):
        for channel, source in EXPECTED.items():
            c.check(same(reader.channel(channel).source, source), f"{label} {name}: {channel} source")
        c.check(reader.channel("Plain").source is None, f"{label} {name}: Plain has no source")
        if group_source:
            c.check(same(reader.group("Engine").source, LOGGER), f"{label} {name}: Engine acquisition source")


def main() -> int:
    c = Checker()
    with tempfile.TemporaryDirectory() as tmp:
        for version in ("4.10", "4.20"):
            for compression in (0, 2):
                path = os.path.join(tmp, f"src_{version}_{compression}.mf4")
                write_source_file(path, version, compression)
                check_sources(path, f"{version}/z{compression}", c)

        source = os.path.join(tmp, "src_4.10_0.mf4")
        cut = os.path.join(tmp, "cut.mf4")
        mf4_rs.cut_mdf_by_time(source, cut, 0.2, 0.6)
        check_sources(cut, "cut", c)
        merged = os.path.join(tmp, "merged.mf4")
        mf4_rs.merge_files(merged, source, source)
        check_sources(merged, "merge", c)
        column = os.path.join(tmp, "column.mf4")
        mf4_rs.to_column_oriented(source, column)
        check_sources(column, "column", c)
    print(f"{c.failures} failure(s)")
    return 1 if c.failures else 0


if __name__ == "__main__":
    sys.exit(main())
