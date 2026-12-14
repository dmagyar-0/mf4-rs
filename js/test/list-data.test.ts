import { test } from "node:test";
import assert from "node:assert/strict";

import "../src/wasm-module-node";
import { Mdf } from "../src/mdf";
import { MdfIndex } from "../src/mdf-index";
import { BytesRangeSource } from "../src/range-source";

// MDF 4.2 ##LD storage: ##DV data blocks plus separate ##DI invalidation
// blocks, read through Mdf and the lazy MdfIndex fragment path (whose
// signalByteRanges must cover the ##DI blocks too).

import { N, buildListData, inval } from "./list-data-fixture";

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
