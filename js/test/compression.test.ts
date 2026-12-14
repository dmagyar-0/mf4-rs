import { test } from "node:test";
import assert from "node:assert/strict";
import { deflateSync } from "node:zlib";

import "../src/wasm-module-node";
import { Mdf } from "../src/mdf";
import { MdfIndex } from "../src/mdf-index";
import { MdfWriter } from "../src/mdf-writer";
import { BytesRangeSource } from "../src/range-source";
import { buildListData, le, rawBlock } from "./list-data-fixture";

// Compressed data (##DZ blocks behind ##HL / ##DL lists) reads exactly like
// the uncompressed file it was made from, through Mdf and through the lazy
// MdfIndex fragment path. The fixtures are written uncompressed, then every
// data stream is cut into chunks that end mid-record (and, for signal data,
// mid-entry), deflated into ##DZ blocks (alternately with byte
// transposition) and appended; the data links are re-pointed.

const RECORDS = 3000;

function buildSource(): Uint8Array {
  const w = new MdfWriter();
  w.initMdfFile();
  const fast = w.addChannelGroup("Fast");
  w.addTimeChannel(fast, "Time");
  w.addFloatChannel(fast, "Value");
  w.addIntChannel(fast, "Count");
  w.addStringChannel(fast, "Label");
  w.startDataBlock(fast);
  for (let i = 0; i < RECORDS; i++) {
    w.writeRecord(fast, [i * 0.01, Math.sin(i * 0.1), i % 500, `label-${i % 29}`.repeat(1 + (i % 3))]);
  }
  w.finishDataBlock(fast);
  const slow = w.addChannelGroup("Slow");
  w.addTimeChannel(slow, "Time");
  w.addFloat32Channel(slow, "Temp");
  w.startDataBlock(slow);
  for (let i = 0; i < 200; i++) w.writeRecord(slow, [i * 0.15, 20 + i * 0.25]);
  w.finishDataBlock(slow);
  return w.finalize();
}

const u64 = (b: Uint8Array, at: number) => Number(new DataView(b.buffer, b.byteOffset).getBigUint64(at, true));
const u32 = (b: Uint8Array, at: number) => new DataView(b.buffer, b.byteOffset).getUint32(at, true);
const id = (b: Uint8Array, at: number) => Buffer.from(b.subarray(at, at + 4)).toString("latin1");

/** Data sections of the block or ##DL chain at `addr`. */
function stream(b: Uint8Array, addr: number): Uint8Array {
  const parts: Uint8Array[] = [];
  while (addr !== 0) {
    if (id(b, addr) === "##DL") {
      for (let i = 1; i < u64(b, addr + 16); i++) {
        const frag = u64(b, addr + 24 + 8 * i);
        parts.push(b.subarray(frag + 24, frag + u64(b, frag + 8)));
      }
      addr = u64(b, addr + 24);
    } else {
      parts.push(b.subarray(addr + 24, addr + u64(b, addr + 8)));
      addr = 0;
    }
  }
  return Buffer.concat(parts);
}

function transpose(data: Uint8Array, cols: number): Uint8Array {
  const rows = Math.floor(data.length / cols);
  const out = new Uint8Array(data.length);
  let k = 0;
  for (let c = 0; c < cols; c++) for (let r = 0; r < rows; r++) out[k++] = data[r * cols + c]!;
  out.set(data.subarray(rows * cols), k);
  return out;
}

/** A ##DZ block replacing a block `org` ("DT", "SD", ...) whose data is `data`. */
function dzBlock(org: string, data: Uint8Array, cols?: number): number[] {
  const zipped = deflateSync(cols ? transpose(data, cols) : data);
  return rawBlock("##DZ", [], [
    ...Buffer.from(org, "latin1"),
    cols ? 1 : 0,
    0,
    ...le(cols ?? 0, 4),
    ...le(data.length, 8),
    ...le(zipped.length, 8),
    ...zipped,
  ]);
}

class Appender {
  readonly out: number[];
  constructor(src: Uint8Array) {
    this.out = Array.from(src);
    while (this.out.length % 8 !== 0) this.out.push(0);
  }
  push(block: number[]): bigint {
    const at = BigInt(this.out.length);
    this.out.push(...block);
    return at;
  }
  link(at: number, target: bigint) {
    this.out.splice(at, 8, ...le(target, 8));
  }
  /** `data` as ##DZ chunks behind ##HL -> ##DL; returns the ##HL address. */
  headerList(org: string, data: Uint8Array, chunk: number, cols?: number): bigint {
    const links: bigint[] = [];
    const offsets: number[] = [];
    for (let i = 0, k = 0; i < data.length; i += chunk, k++) {
      offsets.push(...le(i, 8));
      links.push(this.push(dzBlock(org, data.subarray(i, i + chunk), k % 2 === 0 ? cols : undefined)));
    }
    const dl = this.push(rawBlock("##DL", [0n, ...links], [0, 0, 0, 0, ...le(links.length, 4), ...offsets]));
    return this.push(rawBlock("##HL", [dl], [...le(0, 2), 1, 0, 0, 0, 0, 0]));
  }
}

function compress(src: Uint8Array): Uint8Array {
  const a = new Appender(src);
  for (let dg = u64(src, 64 + 24); dg !== 0; dg = u64(src, dg + 24)) {
    const cg = u64(src, dg + 24 + 8);
    const recordSize = u32(src, cg + 96) + u32(src, cg + 100);
    a.link(dg + 24 + 16, a.headerList("DT", stream(src, u64(src, dg + 24 + 16)), 7001, recordSize));
    for (let cn = u64(src, cg + 24 + 8); cn !== 0; cn = u64(src, cn + 24)) {
      const cnType = src[cn + 24 + 8 * u64(src, cn + 16)];
      const data = u64(src, cn + 24 + 40);
      if (cnType === 1 && data !== 0) a.link(cn + 24 + 40, a.headerList("SD", stream(src, data), 1009));
    }
  }
  return new Uint8Array(a.out);
}

/**
 * The ##LD fixture with its ##DV and ##DI blocks replaced by ##DZ blocks,
 * listed by a new ##LD that gives each block's first sample (not an equal
 * sample count, whose block sizes a range-built index derives without
 * reading the block headers — as if uncompressed).
 */
function compressListData(src: Uint8Array): Uint8Array {
  const a = new Appender(src);
  const dg = u64(src, 64 + 24);
  const ld = u64(src, dg + 24 + 16);
  const links: bigint[] = [];
  for (let i = 1; i < u64(src, ld + 16); i++) {
    const block = u64(src, ld + 24 + 8 * i);
    const org = id(src, block).slice(2);
    links.push(a.push(dzBlock(org, src.subarray(block + 24, block + u64(src, block + 8)), org === "DV" ? 11 : undefined)));
  }
  const flags = (1 << 31) >>> 0; // invalidation present, sample offsets
  a.link(dg + 24 + 16, a.push(rawBlock("##LD", [0n, ...links], [...le(flags, 4), ...le(2, 4), ...le(0, 8), ...le(6, 8)])));
  return new Uint8Array(a.out);
}

const CHANNELS: [string, string][] = [
  ["Fast", "Time"],
  ["Fast", "Value"],
  ["Fast", "Count"],
  ["Fast", "Label"],
  ["Slow", "Temp"],
];

test("compressed (##HL / ##DL / ##DZ) data reads like the original through Mdf and MdfIndex", async () => {
  const plainBytes = buildSource();
  const zipped = compress(plainBytes);
  const plain = Mdf.fromBytes(plainBytes);
  const mdf = Mdf.fromBytes(zipped);
  const lazy = await MdfIndex.fromRangeSource(new BytesRangeSource(zipped));
  const local = MdfIndex.fromBytes(zipped);
  const windows = [{}, { startRecord: 1234, recordCount: 700 }, { startRecord: 0, recordCount: 1 }, { startTime: 3.3, endTime: 17.77 }];
  for (const [group, name] of CHANNELS) {
    for (const window of windows) {
      const options = { group, ...window };
      let expected;
      try {
        expected = plain.read(name, options);
      } catch {
        // A window past the end of the short group is refused alike.
        assert.throws(() => mdf.read(name, options));
        await assert.rejects(lazy.read(name, options));
        continue;
      }
      assert.deepEqual(mdf.read(name, options), expected, `Mdf ${name} ${JSON.stringify(window)}`);
      for (const [what, index] of [["fromRangeSource", lazy], ["fromBytes", local]] as const) {
        assert.deepEqual(await index.read(name, options), expected, `${what} ${name} ${JSON.stringify(window)}`);
        if (name !== "Label") {
          assert.deepEqual(Array.from(await index.values(name, options)), Array.from(plain.values(name, options)));
        }
      }
    }
    assert.deepEqual(await lazy.timeRange(name, group), plain.timeRange(name, group));
  }
  assert.deepEqual(await lazy.readMany(["Value", "Label"], { group: "Fast" }), plain.readMany(["Value", "Label"], { group: "Fast" }));
  for (const m of [plain, mdf, lazy, local]) m.dispose();
});

test("MDF 4.2 ##LD lists of compressed ##DV / ##DI blocks read like the original", async () => {
  const plainBytes = buildListData();
  const zipped = compressListData(plainBytes);
  const plain = Mdf.fromBytes(plainBytes);
  const mdf = Mdf.fromBytes(zipped);
  const lazy = await MdfIndex.fromRangeSource(new BytesRangeSource(zipped));
  for (const name of ["Time", "A", "B"]) {
    for (const options of [{}, { startRecord: 2, recordCount: 6 }, { startTime: 0.25, endTime: 0.75 }]) {
      const expected = plain.read(name, options);
      assert.deepEqual(mdf.read(name, options), expected, `Mdf ${name}`);
      assert.deepEqual(await lazy.read(name, options), expected, `MdfIndex ${name}`);
    }
  }
  for (const m of [plain, mdf, lazy]) m.dispose();
});
