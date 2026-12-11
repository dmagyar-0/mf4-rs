"""Array (``##CA``) channels read by mf4-rs, checked against asammdf.

asammdf writes array signals (a structured numpy dtype whose field holds a
sub-array) as a ``##CN`` with a CN-template ``##CA`` composition. mf4-rs
reads each element as a scalar channel named like asammdf's
``to_dataframe()`` columns (``Vec[1]``, ``Mat[1][2]``, ``Cube[1][0][1]``).

For every element this test checks ``mf4_rs.Mdf`` and ``mf4_rs.MdfIndex``
against

* the numpy arrays the file was written from (ground truth, with the
  conversion and the invalidation mask applied), and
* asammdf's whole-array read ``MDF.get(name).samples[field][:, i, j]``.

``MdfIndex.from_file`` builds from the memory-mapped walk; ``MdfIndex(url)``
(``from_url`` over a local range server) goes through the range-reader walk,
which expands arrays on its own.

asammdf's per-element ``MDF.get("Mat[1][0]")`` is not used as a reference: in
asammdf 8.8 it reads the wrong bytes for elements past the first row of a
multi-dimensional array. asammdf also does not report invalidation bits for
array signals — it drops the invalid records — so invalid samples are checked
against the source mask and asammdf against the valid records.

Exits 0 (skip) if mf4_rs, asammdf or numpy are not importable.
"""

from __future__ import annotations

import functools
import http.server
import itertools
import os
import re
import socketserver
import sys
import tempfile
import threading
import warnings

try:
    import numpy as np
    import mf4_rs
    from asammdf import MDF, Signal
except ImportError as e:  # pragma: no cover
    print(f"SKIP: dependency missing ({e})")
    sys.exit(0)

warnings.simplefilter("ignore")

N = 50


def structured(name: str, dtype: str, shape: tuple[int, ...], values) -> np.ndarray:
    a = np.zeros(N, dtype=[(name, dtype, shape)])
    a[name] = values
    return a


def build(path: str, version: str) -> dict[str, tuple[np.ndarray, np.ndarray | None]]:
    """Write the test file; return ``{field: (physical values, invalid mask)}``."""
    t = np.arange(N) * 0.01
    rng = np.random.default_rng(7)
    vec = rng.normal(size=(N, 3))
    mat = (np.arange(N * 6).reshape(N, 2, 3) - 40).astype(np.int16)
    cube = (np.arange(N * 8).reshape(N, 2, 2, 2) * 0.25).astype(np.float32)
    raw = rng.integers(0, 255, size=(N, 4)).astype(np.uint8)
    inval = np.arange(N) % 7 == 3

    maps = np.zeros(N, dtype=[("Map", "<f8", (2, 3)), ("X", "<f8", (2,)), ("Y", "<f8", (3,))])
    maps["Map"] = rng.normal(size=(N, 2, 3))
    maps["X"] = [1.0, 2.0]
    maps["Y"] = [10.0, 20.0, 30.0]

    mdf = MDF(version=version)
    mdf.append(
        [
            Signal(structured("Vec", "<f8", (3,), vec), t, name="Vec", unit="m"),
            # asammdf's linear conversion is phys = a·raw + b.
            Signal(structured("Mat", "<i2", (2, 3), mat), t, name="Mat", conversion={"a": 0.5, "b": 3.0}),
            Signal(structured("Cube", "<f4", (2, 2, 2), cube), t, name="Cube"),
            Signal(np.arange(N, dtype=np.uint16), t, name="Scalar"),
        ],
        acq_name="Arrays",
    )
    mdf.append(
        [
            Signal(maps, t, name="Map"),
            Signal(structured("Raw", "<u1", (4,), raw), t, name="Raw", invalidation_bits=inval),
        ],
        acq_name="Maps",
    )
    mdf.save(path, overwrite=True)
    return {
        "Vec": (vec, None),
        "Mat": (mat * 0.5 + 3.0, None),
        "Cube": (cube.astype(np.float64), None),
        "Map": (maps["Map"], None),
        "X": (maps["X"], None),
        "Y": (maps["Y"], None),
        "Raw": (raw.astype(np.float64), inval),
    }


class RangeHandler(http.server.SimpleHTTPRequestHandler):
    """Single-range ``Range: bytes=A-B`` file server."""

    def do_GET(self):  # noqa: N802
        with open(self.translate_path(self.path), "rb") as f:
            data = f.read()
        m = re.match(r"bytes=(\d+)-(\d*)", self.headers.get("Range", ""))
        if m:
            start = int(m.group(1))
            end = min(int(m.group(2)) if m.group(2) else len(data) - 1, len(data) - 1)
            body = data[start:end + 1]
            self.send_response(206)
            self.send_header("Content-Range", f"bytes {start}-{end}/{len(data)}")
        else:
            body = data
            self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Accept-Ranges", "bytes")
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


def element_names(field: str, shape: tuple[int, ...]):
    for idx in itertools.product(*(range(d) for d in shape)):
        yield field + "".join(f"[{i}]" for i in idx), idx


def asammdf_field(asam: MDF, field: str) -> tuple[np.ndarray, np.ndarray]:
    """``field``'s whole-array samples and timestamps as asammdf reads them."""
    owner = {"X": "Map", "Y": "Map"}.get(field, field)
    sig = asam.get(owner)
    return np.asarray(sig.samples[field], dtype=np.float64), sig.timestamps


def check(path: str, url: str, version: str, expected) -> int:
    failures = 0
    asam = MDF(path)
    readers = {
        "Mdf": mf4_rs.Mdf.from_file(path),
        "MdfIndex": mf4_rs.MdfIndex.from_file(path),
        "MdfIndex(json)": mf4_rs.MdfIndex.from_json(mf4_rs.MdfIndex.from_file(path).to_json()),
        "MdfIndex(url)": mf4_rs.MdfIndex.from_url(url),
    }
    readers["MdfIndex(json)"].set_source(path)

    # The element channels are exactly asammdf's element columns.
    asam_columns = [c for c in asam.to_dataframe().columns if "[" in c]
    for label, reader in readers.items():
        ours = [c for c in reader.channel_names if "[" in c]
        if sorted(ours) != sorted(asam_columns):
            print(f"FAIL {version} {label}: element names {ours} != asammdf {asam_columns}")
            failures += 1

    for field, (values, mask) in expected.items():
        asam_values, asam_times = asammdf_field(asam, field)
        valid = np.ones(N, dtype=bool) if mask is None else ~mask
        for name, idx in element_names(field, values.shape[1:]):
            truth = values[(slice(None),) + idx].astype(np.float64)
            from_asam = asam_values[(slice(None),) + idx]
            if not np.allclose(truth[valid], from_asam):
                print(f"FAIL {version} {name}: asammdf whole-array read disagrees with the source")
                failures += 1
            if mask is not None:
                truth = np.where(mask, np.nan, truth)
            for label, reader in readers.items():
                got = reader.values(name)
                signal = reader.read(name)
                if not np.allclose(got, truth, equal_nan=True):
                    print(f"FAIL {version} {label} {name}: {got[:6]} != {truth[:6]}")
                    failures += 1
                if not np.allclose(signal.timestamps[valid], asam_times):
                    print(f"FAIL {version} {label} {name}: timestamps differ from asammdf")
                    failures += 1
                if not np.allclose(got[valid], from_asam):
                    print(f"FAIL {version} {label} {name}: differs from asammdf")
                    failures += 1
            # A window reads the same slice.
            window = readers["MdfIndex"].values(name, start_record=10, record_count=5)
            if not np.allclose(window, truth[10:15], equal_nan=True):
                print(f"FAIL {version} windowed {name}")
                failures += 1

    unit = readers["Mdf"].channel("Vec[2]")
    if unit is None or unit.unit != "m":
        print(f"FAIL {version}: Vec[2] metadata {unit}")
        failures += 1
    if readers["Mdf"].channel("Vec") is not None:
        print(f"FAIL {version}: the array channel itself should be replaced by its elements")
        failures += 1
    return failures


def main() -> int:
    failures = 0
    with tempfile.TemporaryDirectory() as tmp:
        handler = functools.partial(RangeHandler, directory=tmp)
        with socketserver.ThreadingTCPServer(("127.0.0.1", 0), handler) as srv:
            threading.Thread(target=srv.serve_forever, daemon=True).start()
            for version in ("4.10", "4.20"):
                name = f"arrays_{version}.mf4"
                path = os.path.join(tmp, name)
                expected = build(path, version)
                url = f"http://127.0.0.1:{srv.server_address[1]}/{name}"
                f = check(path, url, version, expected)
                print(f"{'ok  ' if f == 0 else 'FAIL'} arrays written by asammdf {version}")
                failures += f
            srv.shutdown()
    print(f"{failures} failure(s)")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
