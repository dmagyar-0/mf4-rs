"""File attachments (``##AT`` blocks) between mf4-rs and asammdf.

* asammdf reads the attachments ``MdfWriter.add_attachment`` writes (plain,
  zlib-compressed, empty) with the same name, MIME type, comment, data and
  MD5 checksum.
* mf4-rs lists and reads the attachments asammdf writes (embedded,
  compressed, external) through ``Mdf``, ``MdfIndex.from_file``, a JSON index
  and ``MdfIndex.from_url`` — and reads a channel that references an
  attachment (``cn_at_reference`` links, which move the ``##CN`` data
  section) with the right values.
* ``cut_mdf_by_time``, ``merge_files`` and ``to_column_oriented`` keep the
  attachments: asammdf reads them back from the outputs, and after cut / merge
  the channel still references its attachment.

Exits 0 (skip) if mf4_rs, asammdf or numpy are not importable.
"""

from __future__ import annotations

import functools
import hashlib
import http.server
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

BIG = bytes((i * 7) % 251 for i in range(50_000))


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


class Checker:
    def __init__(self):
        self.failures = 0

    def eq(self, what, actual, expected):
        if actual != expected:
            print(f"FAIL {what}: {actual!r} != {expected!r}")
            self.failures += 1

    def true(self, what, cond):
        if not cond:
            print(f"FAIL {what}")
            self.failures += 1


def raises(call) -> bool:
    try:
        call()
    except mf4_rs.MdfException:
        return True
    return False


def asam_md5(at) -> str | None:
    """asammdf's MD5 of an attachment, as hex (None when not valid)."""
    if not at.flags & 4:
        return None
    return bytes(at.md5_sum).hex()


def test_asammdf_reads_mf4rs(tmp: str, c: Checker) -> None:
    path = os.path.join(tmp, "written.mf4")
    w = mf4_rs.MdfWriter(path)
    w.init_mdf_file()
    w.add_attachment("notes.txt", b"hello attachment", "text/plain", "a note")
    g = w.add_channel_group("G")
    w.add_time_channel(g, "Time")
    w.add_float_channel(g, "X")
    w.start_data_block(g)
    w.write_columns(g, [np.arange(5.0), np.arange(5.0) * 2])
    w.finish_data_block(g)
    w.add_attachment("big.bin", BIG, "application/octet-stream", compress=True)
    w.add_attachment("empty.dat", b"")
    w.finalize()

    asam = MDF(path)
    expected = [
        ("notes.txt", "text/plain", "a note", b"hello attachment", False),
        ("big.bin", "application/octet-stream", "", BIG, True),
        ("empty.dat", "", "", b"", False),
    ]
    c.eq("asammdf attachment count", len(asam.attachments), len(expected))
    for i, (name, mime, comment, data, compressed) in enumerate(expected):
        at = asam.attachments[i]
        c.eq(f"asammdf name {i}", at.file_name, name)
        c.eq(f"asammdf mime {i}", at.mime or "", mime)
        c.eq(f"asammdf comment {i}", at.comment or "", comment)
        c.eq(f"asammdf compressed {i}", bool(at.flags & 2), compressed)
        c.eq(f"asammdf md5 {i}", asam_md5(at), hashlib.md5(data).hexdigest())
        got, _path, _md5 = asam.extract_attachment(i)
        c.eq(f"asammdf data {i}", bytes(got), data)
    c.true("asammdf reads the signal", np.array_equal(asam.get("X").samples, np.arange(5.0) * 2))
    print("ok   asammdf reads attachments written by mf4-rs")


def build_asammdf(path: str, version: str) -> None:
    m = MDF(version=version)
    m.attach(b"embedded raw " * 10, file_name="raw.txt", comment="raw one", compression=False, mime="text/plain")
    m.attach(BIG, file_name="comp.bin", compression=True)
    m.attach(b"", file_name="external.dbc", embedded=False)
    t = np.arange(20, dtype=float) * 0.1
    sig = Signal(np.arange(20, dtype=np.float64) * 3, t, name="Sig", attachment=(b"channel database", "chan.dbc", None))
    u16 = Signal(np.arange(20, dtype=np.uint16), t, name="U16")
    m.append([sig, u16])
    m.save(path, overwrite=True, compression=0)


def check_reader(label: str, reader, asam: MDF, c: Checker) -> None:
    infos = reader.attachments
    c.eq(f"{label}: attachment count", len(infos), len(asam.attachments))
    for i, (info, at) in enumerate(zip(infos, asam.attachments)):
        c.eq(f"{label}: name {i}", info.file_name, at.file_name)
        c.eq(f"{label}: embedded {i}", info.embedded, bool(at.flags & 1))
        c.eq(f"{label}: compressed {i}", info.compressed, bool(at.flags & 1) and bool(at.flags & 2))
        c.eq(f"{label}: md5 {i}", info.md5, asam_md5(at))
        if at.mime:
            c.eq(f"{label}: mime {i}", info.mime_type, at.mime)
        if at.comment:
            c.true(f"{label}: comment {i} ({info.comment!r})", at.comment in (info.comment or ""))
        if info.embedded:
            data, _path, _md5 = asam.extract_attachment(i)
            c.eq(f"{label}: data {i}", reader.attachment_data(i), bytes(data))
            c.eq(f"{label}: original_size {i}", info.original_size, len(data))
        else:
            c.true(f"{label}: external attachment {i} has no data", raises(lambda: reader.attachment_data(i)))
    c.true(f"{label}: index out of range", raises(lambda: reader.attachment_data(len(infos))))
    # The channel referencing an attachment decodes correctly.
    for name in ("Sig", "U16"):
        c.true(
            f"{label}: values of {name}",
            np.array_equal(reader.values(name), np.asarray(asam.get(name).samples, dtype=np.float64)),
        )
    info = reader.channel("Sig")
    c.eq(f"{label}: Sig type", (info.data_type, info.bit_count), ("FloatLE", 64))


def test_mf4rs_reads_asammdf(tmp: str, url_base: str, c: Checker) -> None:
    for version in ("4.10", "4.20"):
        name = f"asam_{version}.mf4"
        path = os.path.join(tmp, name)
        build_asammdf(path, version)
        asam = MDF(path)
        if version == "4.10":  # asammdf < 8.8 writes no cn_at_reference into 4.20 files
            c.eq(f"{version}: Sig references its attachment", referenced_attachments(path, "Sig"), ["chan.dbc"])
        index = mf4_rs.MdfIndex.from_file(path)
        reloaded = mf4_rs.MdfIndex.from_json(index.to_json())
        reloaded.set_source(path)
        readers = {
            "Mdf": mf4_rs.Mdf.from_file(path),
            "MdfIndex": index,
            "MdfIndex(json)": reloaded,
            "MdfIndex(url)": mf4_rs.MdfIndex.from_url(f"{url_base}/{name}"),
        }
        before = c.failures
        for label, reader in readers.items():
            check_reader(f"{version} {label}", reader, asam, c)
        print(f"{'ok  ' if c.failures == before else 'FAIL'} mf4-rs reads attachments written by asammdf {version}")


def referenced_attachments(path: str, channel: str) -> list[str]:
    """File names of the attachments the ``##CN`` of ``channel`` links to (``cn_at_reference``)."""
    layout = mf4_rs.Mdf.from_file(path).file_layout()
    by_offset = {b.offset: b for b in layout.blocks}
    cn = next(b for b in layout.blocks if b.block_type == "##CN" and f"'{channel}'" in b.description)
    names = []
    for link in cn.links:
        if link.name.startswith("attachment_addr"):
            at = by_offset[link.target]
            names.append(re.search(r"'(.*)'", at.description).group(1))
    return names


def linked_attachment(asam: MDF, channel: str) -> str | None:
    for group in asam.groups:
        for ch in group.channels:
            if ch.name == channel and ch.attachment is not None:
                return asam.attachments[ch.attachment].file_name
    return None


def same_attachments(what: str, path: str, source: MDF, c: Checker) -> MDF:
    out = MDF(path)
    c.eq(f"{what}: names", [a.file_name for a in out.attachments], [a.file_name for a in source.attachments])
    for i, at in enumerate(source.attachments):
        if at.flags & 1:
            c.eq(f"{what}: data {i}", bytes(out.extract_attachment(i)[0]), bytes(source.extract_attachment(i)[0]))
    return out


def test_tools_keep_attachments(tmp: str, c: Checker) -> None:
    before = c.failures
    src = os.path.join(tmp, "asam_4.10.mf4")
    source = MDF(src)

    cut = os.path.join(tmp, "cut.mf4")
    mf4_rs.cut_mdf_by_time(src, cut, 0.5, 1.0)
    out = same_attachments("cut", cut, source, c)
    c.eq("cut: Sig keeps its attachment", referenced_attachments(cut, "Sig"), ["chan.dbc"])
    c.eq("cut: asammdf sees the link", linked_attachment(out, "Sig"), "chan.dbc")
    c.true("cut: Sig values", np.allclose(out.get("Sig").samples, np.arange(5, 11) * 3.0))

    merged = os.path.join(tmp, "merged.mf4")
    mf4_rs.merge_files(merged, src, cut)
    out = same_attachments("merge (identical attachments once)", merged, source, c)
    c.eq("merge: Sig keeps its attachment", referenced_attachments(merged, "Sig"), ["chan.dbc"])
    c.eq("merge: asammdf sees the link", linked_attachment(out, "Sig"), "chan.dbc")
    c.eq("merge: Sig samples", len(out.get("Sig").samples), 26)

    column = os.path.join(tmp, "column.mf4")
    mf4_rs.to_column_oriented(src, column)
    same_attachments("to_column_oriented", column, source, c)
    reader = mf4_rs.MdfIndex.from_file(column)
    c.eq("to_column_oriented: index data", reader.attachment_data(1), BIG)
    print(f"{'ok  ' if c.failures == before else 'FAIL'} cut / merge / to_column_oriented keep attachments")


def main() -> int:
    c = Checker()
    with tempfile.TemporaryDirectory() as tmp:
        handler = functools.partial(RangeHandler, directory=tmp)
        with socketserver.ThreadingTCPServer(("127.0.0.1", 0), handler) as srv:
            threading.Thread(target=srv.serve_forever, daemon=True).start()
            url_base = f"http://127.0.0.1:{srv.server_address[1]}"
            test_asammdf_reads_mf4rs(tmp, c)
            test_mf4rs_reads_asammdf(tmp, url_base, c)
            test_tools_keep_attachments(tmp, c)
            srv.shutdown()
    print(f"{c.failures} failure(s)")
    return 1 if c.failures else 0


if __name__ == "__main__":
    sys.exit(main())
