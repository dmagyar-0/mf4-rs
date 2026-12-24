import { test } from "node:test";
import assert from "node:assert/strict";
import * as http from "node:http";
import * as os from "node:os";
import * as path from "node:path";
import * as fsp from "node:fs/promises";
import type { AddressInfo } from "node:net";

import { Mdf } from "../src/mdf";
import { MdfIndex } from "../src/mdf-index";
import { MdfWriter } from "../src/mdf-writer";
import { BytesRangeSource, FetchRangeSource, type RangeSource } from "../src/range-source";
import { FileRangeSource } from "../src/file-range-source";
import { buildSampleFile } from "./helpers";

/** Counts the reads of `source`. */
class Counted implements RangeSource {
  reads = 0;
  constructor(private readonly source: RangeSource, private readonly claimed?: number) {}
  size = async () => this.claimed ?? (await this.source.size!());
  read(offset: number, length: number) {
    this.reads++;
    return this.source.read(offset, length);
  }
}

test("reads past the end of a cut-off file fail instead of asking again", async () => {
  const { bytes } = buildSampleFile(5000);
  const cut = bytes.slice(0, Math.floor(bytes.length * 0.6));
  const remote = new Counted(new BytesRangeSource(cut));
  for (const index of [MdfIndex.fromBytes(cut), await MdfIndex.fromRangeSource(remote)]) {
    remote.reads = 0;
    const window = { startRecord: 0, recordCount: 4000 };
    await assert.rejects(index.values("Value", window), /too small|past the end/i);
    await assert.rejects(index.read("Value", window));
    await assert.rejects(index.readMany(["Value", "Count"], window));
    await assert.rejects(index.values("Value", { startTime: 0, endTime: 45 }));
    await assert.rejects(index.timeRange("Value"));
    assert.ok(remote.reads < 50, `${remote.reads} reads`);
    // The intact part can be read.
    assert.equal((await index.values("Count", { startRecord: 0, recordCount: 10 }))[9], 9);
    index.dispose();
  }
});

test("a conversion link past the end of the file fails at once", async () => {
  const writer = new MdfWriter();
  writer.initMdfFile();
  const group = writer.addChannelGroup("G");
  writer.addTimeChannel(group, "T");
  writer.addLinearConversion(writer.addFloatChannel(group, "V"), 1, 2);
  writer.startDataBlock(group);
  writer.writeRecord(group, [0, 1]);
  const bytes = writer.finalize();
  writer.dispose();
  // cn_cc_conversion of the channel that has one.
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const link = (at: number) => Number(view.getBigUint64(at, true));
  const cn = link(link(link(link(64 + 24) + 32) + 32) + 24);
  assert.notEqual(link(cn + 56), 0);
  view.setBigUint64(cn + 56, 1n << 40n, true);
  const source = new Counted(new BytesRangeSource(bytes));
  const index = await MdfIndex.fromRangeSource(source);
  source.reads = 0;
  await assert.rejects(index.read("V"));
  await assert.rejects(index.values("V"));
  await assert.rejects(index.readMany(["V"]));
  await assert.rejects(index.conversion("V"));
  await assert.rejects(index.values("V", { startRecord: 0 }));
  assert.equal((await index.values("V", { raw: true }))[0], 1);
  assert.ok(source.reads < 50, `${source.reads} reads`);
  index.dispose();
});

test("an index build refuses a source that ends early", async () => {
  const { bytes } = buildSampleFile(10);
  class Short implements RangeSource {
    reads = 0;
    size = async () => bytes.length + 1000;
    async read(offset: number, length: number) {
      this.reads++;
      return bytes.slice(0, 300).subarray(Math.min(offset, 300), Math.min(offset + length, 300));
    }
  }
  const source = new Short();
  await assert.rejects(MdfIndex.fromRangeSource(source), /returned none/);
  assert.ok(source.reads < 10);
});

test("dispose() can be called again, and use after it is reported", () => {
  const { bytes } = buildSampleFile(3);
  for (const object of [Mdf.fromBytes(bytes), MdfIndex.fromBytes(bytes), new MdfWriter()]) {
    object.dispose();
    object.dispose();
    object[Symbol.dispose]();
  }
  const mdf = Mdf.fromBytes(bytes);
  mdf.dispose();
  assert.throws(() => mdf.groups(), /has been disposed/);
});

test("indices, start times, numbers and buffers are checked, not converted", async () => {
  const writer = new MdfWriter();
  writer.initMdfFile();
  for (const wrong of [-1n, 2n ** 64n + 5n]) {
    assert.throws(() => writer.setStartTime(wrong), /start time/);
  }
  writer.setStartTime(2n ** 63n);
  writer.addAttachment("a", new Uint8Array([1]));
  writer.addAttachment("b", new Uint8Array([2, 3]).buffer as unknown as Uint8Array);
  assert.throws(() => writer.addAttachment("c", "hello" as unknown as Uint8Array), TypeError);
  const group = writer.addChannelGroup("G");
  writer.addTimeChannel(group, "T");
  writer.startDataBlock(group);
  assert.throws(() => writer.writeRecord(group, [10n ** 400n]));
  writer.writeRecord(group, [10n ** 30n]);
  const bytes = writer.finalize();
  writer.dispose();
  assert.throws(() => Mdf.fromBytes("x" as unknown as Uint8Array), TypeError);
  const mdf = Mdf.fromBytes(new Uint8Array(bytes).buffer as unknown as Uint8Array);
  const index = MdfIndex.fromBytes(bytes);
  assert.equal(mdf.startTimeNs(), 2n ** 63n);
  assert.deepEqual([...mdf.values("T")], [1e30]);
  assert.deepEqual([...mdf.attachmentData(1)], [2, 3]);
  assert.deepEqual([...(await index.attachmentData(1))], [2, 3]);
  for (const wrong of [NaN, 1.9, -1, 2 ** 32, 2, undefined, "x"]) {
    assert.throws(() => mdf.attachmentData(wrong as number), `${wrong}`);
    await assert.rejects(index.attachmentData(wrong as number), `${wrong}`);
  }
  mdf.dispose();
  index.dispose();
});

test("FileRangeSource recovers from a failed open", async () => {
  const dir = await fsp.mkdtemp(path.join(os.tmpdir(), "mf4-rs-test-"));
  const file = path.join(dir, "later.bin");
  const source = new FileRangeSource(file);
  await assert.rejects(source.size(), /ENOENT/);
  await source.close();
  await fsp.writeFile(file, new Uint8Array(5));
  assert.equal(await source.size(), 5);
  await source.close();
  await source.close();
  await fsp.rm(dir, { recursive: true });
});

test("concurrent reads share one download when the server ignores Range", async () => {
  const { bytes } = buildSampleFile(2000);
  let failures = 1;
  let sent = 0;
  const server = http.createServer((_req, res) => {
    res.writeHead(200, { "Content-Length": bytes.length });
    res.write(bytes.subarray(0, 1000));
    // Late enough for the other requests to arrive.
    setTimeout(() => {
      if (failures-- > 0) {
        res.destroy(); // cut off: transient, so this download is repeated
        return;
      }
      if (!res.destroyed) {
        sent++;
        res.end(bytes.subarray(1000));
      }
    }, 100);
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  try {
    const url = `http://127.0.0.1:${(server.address() as AddressInfo).port}/f.mf4`;
    const source = new FetchRangeSource(url, undefined, { retryDelayMs: 1 });
    const parts = await Promise.all([0, 100, 5000, 9000].map((at) => source.read(at, 50)));
    parts.forEach((part, i) => {
      const at = [0, 100, 5000, 9000][i]!;
      assert.deepEqual([...part], [...bytes.subarray(at, at + 50)]);
    });
    assert.ok(sent <= 1, `${sent} full bodies sent`);
    assert.deepEqual([...(await source.read(7, 3))], [...bytes.subarray(7, 10)]);

    // A refused download is reported by every read.
    const small = new FetchRangeSource(url, undefined, { maxFullDownloadBytes: 10 });
    const results = await Promise.allSettled([small.read(0, 5), small.read(5, 5)]);
    for (const r of results) {
      assert.ok(r.status === "rejected" && /download the whole file/.test(String(r.reason)));
    }
  } finally {
    server.closeAllConnections();
    await new Promise((resolve) => server.close(resolve));
  }
});

test("an unusable URL is refused without retries, and messages hide the query", async () => {
  const start = Date.now();
  await assert.rejects(MdfIndex.fromUrl("/data/x.mf4"));
  await assert.rejects(MdfIndex.fromUrl("s3://bucket/x.mf4"));
  assert.ok(Date.now() - start < 300);
  const source = new FetchRangeSource("https://user:pw@host/f.mf4?sig=SECRET", () => new Promise(() => {}), {
    timeoutMs: 5,
    retries: 0,
  });
  await assert.rejects(source.read(0, 1), (e: Error) => {
    assert.match(e.message, /https:\/\/host\/f\.mf4 sent nothing/);
    return !/SECRET|pw/.test(e.message);
  });
});
