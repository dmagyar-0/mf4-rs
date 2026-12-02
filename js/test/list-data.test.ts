import { test } from "node:test";
import assert from "node:assert/strict";

import "../src/wasm-module-node";
import { Mdf } from "../src/mdf";
import { MdfIndex } from "../src/mdf-index";
import { BytesRangeSource } from "../src/range-source";

// MDF 4.2 ##LD storage: ##DV data blocks plus separate ##DI invalidation
// blocks, read through Mdf and the lazy MdfIndex fragment path (whose
// signalByteRanges must cover the ##DI blocks too).

const N = 10;

function rawBlock(id: string, links: bigint[], data: number[]): number[] {
  const len = 24 + links.length * 8 + data.length;
  const out: number[] = [...Buffer.from(id, "latin1"), 0, 0, 0, 0];
  const u64 = (v: bigint) => {
    for (let i = 0n; i < 8n; i++) out.push(Number((v >> (8n * i)) & 0xffn));
  };
  u64(BigInt(len));
  u64(BigInt(links.length));
  links.forEach(u64);
  out.push(...data);
  while (out.length % 8 !== 0) out.push(0);
  return out;
}

const le = (v: number | bigint, bytes: number): number[] => {
  const b = BigInt(v);
  return Array.from({ length: bytes }, (_, i) => Number((b >> BigInt(8 * i)) & 0xffn));
};

function cnData(type: number, sync: number, dataType: number, byteOffset: number, bits: number, flags: number, invalBit: number): number[] {
  return [type, sync, dataType, 0, ...le(byteOffset, 4), ...le(bits, 4), ...le(flags, 4), ...le(invalBit, 4), ...new Array(52).fill(0)];
}

/** Invalidation byte of record i: A (bit 0) invalid when i % 4 == 1, B (bit 1) when i % 3 == 0. */
const inval = (i: number) => Number(i % 4 === 1) | (Number(i % 3 === 0) << 1);

/** Group G (Time, A u16, B u8; one invalidation byte) listed by one ##LD of two ##DV + two ##DI blocks. */
function buildListData(): Uint8Array {
  const f: number[] = new Array(64 + 104).fill(0);
  f.splice(0, 8, ...Buffer.from("MDF     "));
  f.splice(8, 8, ...Buffer.from("4.20    "));
  f.splice(16, 8, ...Buffer.from("handmade"));
  f.splice(28, 2, ...le(420, 2));
  const push = (b: number[]): bigint => {
    const at = BigInt(f.length);
    f.push(...b);
    return at;
  };
  const txt = (s: string) => rawBlock("##TX", [], [...Buffer.from(s), 0]);
  const [g, time, a, b] = ["G", "Time", "A", "B"].map((s) => push(txt(s))) as [bigint, bigint, bigint, bigint];
  const cnB = push(rawBlock("##CN", [0n, 0n, b, 0n, 0n, 0n, 0n, 0n], cnData(0, 0, 0, 10, 8, 2, 1)));
  const cnA = push(rawBlock("##CN", [cnB, 0n, a, 0n, 0n, 0n, 0n, 0n], cnData(0, 0, 0, 8, 16, 2, 0)));
  const cnT = push(rawBlock("##CN", [cnA, 0n, time, 0n, 0n, 0n, 0n, 0n], cnData(2, 1, 4, 0, 64, 0, 0)));
  const cg = push(rawBlock("##CG", [0n, cnT, g, 0n, 0n, 0n], [...le(0, 8), ...le(N, 8), ...le(0, 8), ...le(11, 4), ...le(1, 4)]));
  const record = (i: number) => [...new Uint8Array(new Float64Array([i * 0.1]).buffer), ...le(100 + i, 2), (3 * i) & 0xff];
  const dv: bigint[] = [];
  const di: bigint[] = [];
  for (const [first, n] of [[0, 6], [6, 4]] as const) {
    const ids = Array.from({ length: n }, (_, k) => first + k);
    dv.push(push(rawBlock("##DV", [], ids.flatMap(record))));
    di.push(push(rawBlock("##DI", [], ids.map(inval))));
  }
  const flags = (1 | (1 << 31)) >>> 0; // equal sample count, invalidation present
  const ld = push(rawBlock("##LD", [0n, ...dv, ...di], [...le(flags, 4), ...le(2, 4), ...le(6, 8)]));
  const dg = push(rawBlock("##DG", [0n, cg, ld, 0n], new Array(8).fill(0)));
  f.splice(64, 104, ...rawBlock("##HD", [dg, 0n, 0n, 0n, 0n, 0n], new Array(32).fill(0)));
  return new Uint8Array(f);
}

test("##LD + ##DI storage reads the same through Mdf and the lazy MdfIndex", async () => {
  const bytes = buildListData();
  const mdf = Mdf.fromBytes(bytes);
  const index = await MdfIndex.fromRangeSource(new BytesRangeSource(bytes));
  for (const [name, bit, value] of [["A", 1, (i: number) => 100 + i], ["B", 2, (i: number) => 3 * i]] as const) {
    const values = Array.from(mdf.values(name));
    values.forEach((v, i) => {
      if (inval(i) & bit) assert.ok(Number.isNaN(v), `${name}[${i}] invalid`);
      else assert.equal(v, value(i), `${name}[${i}]`);
    });
    assert.deepEqual(Array.from(await index.values(name)), values, `${name} values`);
    const whole = mdf.read(name);
    assert.deepEqual(await index.read(name), whole, `${name} read`);
    for (const options of [{ startRecord: 2, recordCount: 6 }, { startTime: 0.25, endTime: 0.75 }]) {
      assert.deepEqual(await index.read(name, options), mdf.read(name, options), `${name} ${JSON.stringify(options)}`);
      assert.deepEqual(Array.from(await index.values(name, options)), Array.from(mdf.values(name, options)));
    }
  }
  assert.deepEqual(await index.readMany(["A", "B"]), [mdf.read("A"), mdf.read("B")]);
  mdf.dispose();
  index.dispose();
});
