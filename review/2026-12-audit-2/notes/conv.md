# CONVERSIONS AND VALUE SEMANTICS (CONV)

Harness: `$S/work/conv/gen.py` writes files byte by byte from the MDF 4 layout (neither library writes them) and reads each channel five ways:
`Mdf.read`, `Mdf.values`, `MdfIndex` (after a JSON round trip) `.read`/`.values`, and asammdf 8.8.35. Run `$S/work/bind/venv/bin/python t1.py` .. `t4.py` there.
The MDF standard's text was not at hand; statements about it are from memory and marked so.

## CONV-1: a formula the parser does not know returns raw values as if they were physical
- Severity high, effort S (error) + S/M (more functions), evidence: reproduced
- Where: `src/blocks/conversion/linear.rs:66` (`eval_formula(..).unwrap_or(raw)`), grammar in `formula.rs:85-120` and `Formula::parse`; also `apply_algebraic` with no formula text (NIL link).
- Problem: the read succeeds, the unit is the physical one, and the numbers are the raw ones. Nothing tells the caller. The behaviour is
  stated only in a private code comment, not in docs/API.md or docs/asammdf-comparison.md (that only says "More functions" for asammdf).
- Reproduction (`t2.py`, FloatLE channel, X = 4, -3, 2.5, 0.5); mf4-rs returned `[4.0, -3.0, 2.5, 0.5]` for every one of:
  `pow(X,2)`, `SQRT(abs(X))`, `Abs(X)`, `LOG10(X)`, `log2(X)`, `log1p(X)`, `expm1(X)`, `arcsin(X/10)`, `arctan(X)`, `arctan2(X,1)`,
  `sgn(X)`, `sign(X)`, `trunc(X)`, `X>1`, `X==4`, `where(X>1,X,0)`, `(X>1)*X`, `X&1`, `X//2`, `X*INF`, `X+NaN`, `X * PI`, `2X`, `X*1,5`.
  asammdf evaluates these correctly: `log2` [2, nan, 1.32, -1], `log1p`, `arcsin`, `arctan`, `arctan2`, `sign`, `trunc`, `X>1`, `where(..)` [4, 0, 2.5, 0], `X//2`, `X*INF`, `X+NaN`.
- Who is right: asammdf for that list. For `pow`, `Abs`, `PI` (and for `^`, `ln`, `asin`, `max`, which mf4-rs does right) asammdf also returns raw values
  silently in this venv (it swallows the error when sympy is missing); neither is right. `pow` is a function of the ASAM formula syntax (from memory).
- Fix: (a) add as plain table entries `pow` (2 arguments), `arcsin/arccos/arctan/arcsinh/arccosh/arctanh/arctan2`, `log2`, `log1p`, `expm1`, `trunc`, `sgn`/`sign`
  (note Rust `signum(0.0)` is 1, sign(0) must be 0), constants `INF`, `NaN`, `PI`; then comparisons and `where`.
  (b) for what still does not parse, fail the converted read with an error that names the formula; `raw` reads keep working.
  An error, not `NaN`: `NaN` cannot be told from an invalid sample.
- Impact: (a) only changes values that are wrong today. (b) changes behaviour: a read that returned raw values now fails. No signature changes.
  The pass-through is deliberate so far: `tests/read_path_regressions.rs:850-852` pins it for `X +* 2`, `Y + 1` and `foo(X)`, so those cases would have to change.
  It is therefore a decision for the maintainer, while (a) can be done without one (or, at the least, document the pass-through). By reading only: cut and merge do not evaluate signal formulas, but a master channel's formula would be affected.
- Test: table of the formulas above against known values in `formula.rs`; an integration test that `sin(` gives an error from `Mdf` and `MdfIndex` and that `raw` still reads.

## CONV-2: CANopen date/time and complex channels read as "no value", like invalid samples
- Severity medium, effort S (error or docs) / M (decode), evidence: reproduced
- Where: `src/parsing/decoder.rs`, last arm of `decode_value_internal` (`_ => Some(DecodedValue::Unknown)`); `src/python.rs:59` and `src/wasm.rs:65` map `Unknown` to `None`/`null`.
- Problem: docs/API.md:281-283 lists `CanOpenDate`, `CanOpenTime`, `ComplexLE`, `ComplexBE` as types met "when reading"; nothing says their data cannot be read.
  In Python and TypeScript the result is the same as for a channel whose samples are all invalid.
- Reproduction (`t3.py`): types 13, 14, 15, 16 -> `read` gives `[None, None, None, None]`; asammdf gives the date fields, `(10000, 1)` for the time, and `(1+2j)`. asammdf is right.
- Fix, smallest: return the stored bytes as `DecodedValue::ByteArray` (no new variant; the caller can decode them, and `data_type` names the format), and say so in docs/API.md.
  Alternative: only document it. Decoding into new variants is an addition to the cross-language contract, best left for a feature request.
- Impact: `Unknown`/`None` becomes bytes for these four types; `values()` stays `NaN`. No API change.
- Test: one file per type, `Mdf` and `MdfIndex` give the record's bytes.

## CONV-3: interpolated table is not exact at its own breakpoints
- Severity low, effort S, evidence: reproduced
- Where: `src/blocks/conversion/table_lookup.rs`, `lookup_table`: the segment is the one whose *upper* key is >= raw, so an input equal to a key is computed as `v0 + 1*(v1-v0)`.
- Reproduction (`t4.py`): 389 random breakpoints with 2-decimal values, read exactly at the keys: 125 differ from the table (`-12.08` -> `-12.079999999999998`); `np.interp`/asammdf: 0.
  Contrived worst case: table (-1, 1e20), (1, 0.3), (2, 5) at X = 1 gives `0.0`; asammdf 0.3. The table entry is the definition, so asammdf is right.
- Fix: in the `interp` branch, `if raw == k1 { return Some(v1) }`.
- Impact: last-digit changes, only at exact keys. No API change. With a repeated key (a step) keep today's choice (first entry), which this fix does.
  `tests/read_path_regressions.rs` compares with a copy of the old formula (`reference_lookup`); it needs the same line.
- Test: `lookup_table` at every key of a table returns the stored value bit for bit.

## CONV-4: a rational conversion that is really linear gives NaN for infinite input
- Severity low, effort S, evidence: reproduced
- Where: `src/blocks/conversion/linear.rs:33` (`p1 * raw * raw` is `0 * inf` = NaN when P1 = 0).
- Reproduction (`t1.py`): P = (0,2,0,0,0,1), X = +inf/-inf -> `nan, nan`; asammdf `inf, -inf` (right: the function is y = 2x). Finite inputs agree, also 1e200, where mf4-rs is right and asammdf gives NaN for the general form.
- Fix: when P1 = P4 = P5 = 0, evaluate `(p2*raw + p3) / p6`.
- Impact: finite results stay the same bits (adding `0*x*x` changes nothing, except possibly the sign of a zero); only infinities change.
- Test: the case above.

## Differences where mf4-rs is right or the case is open (no finding)
- Range table with an integer channel: asammdf 8.8.35 returned the default or a wrong row (0 in [0,1] -> default, 53-bit value -> last row); mf4-rs right (upper bound included for integers, excluded for floats).
- Mixed text/number results (value-to-text, range-to-text with nested conversions): asammdf turns the texts into NaN, mf4-rs keeps both. Value-to-text without default: mf4-rs passes the number through, asammdf gives empty text.
- No-interpolation table at NaN: mf4-rs NaN, asammdf the last value. mf4-rs is better.
- Repeated key in an interpolated table (step at X=1, 10 then 20): mf4-rs 10, asammdf 20. The standard wants increasing keys (from memory), so no right answer.
- Text-to-text with a NIL output: mf4-rs keeps the input, asammdf gives an empty text. I could not check the standard; open. Without a match and default: mf4-rs keeps the input, asammdf empty.
- Bitfield text: `A = on` against asammdf `A=on`; a group without a text is left out, asammdf adds `B=`. Presentation only.
- Text-to-value on UTF-16 text: mf4-rs matches, asammdf does not.
- `log` is the natural logarithm, deliberately as in asammdf. From memory, the ASAM formula syntax defines `log` as base 10 (`ln` natural); worth a look by someone who has the text.
- Linear (0, 1) on 64-bit integers gives a float and so rounds above 2^53, asammdf keeps the integer. Python signals are documented as float64 anyway.

## Checked and fine
- Integers: types 0-3, all bit offsets 0-7 and widths 1-64, 2048 channels x 6 samples through `Mdf` and `MdfIndex`, `read` and `values`, against exact arithmetic (compared as f64): 0 differences. Sign extension and big-endian right.
- Big-endian f32/f64 with linear and table conversions.
- `read` / `values` / `MdfIndex` after JSON agree for every conversion case in t1-t4 (the script flags any difference; none in t1, t4 or the special types of t3).
- Rational with zero denominator (inf); table edges, ties (lower entry), one entry, unsorted keys (no crash); range gaps, default, NaN input; nested conversions as entry and as default, also with a single range; NIL texts.
- Formulas: precedence, `-X^2`, right-grouping powers, `X^-1`, whitespace, exponents, `X1`, against known values and asammdf where it can evaluate them.
- Bitfield masks up to bit 63; masks survive the JSON index (`float_roundtrip` is on, NaN patterns are kept as hex).
- Fast loop against value-by-value: same expression `a + b * v` by reading; the BE and odd-width sweep covers the slow path.
- Physical range and inverse conversion are metadata only, never applied to values; the same as asammdf.
- Value-to-text searches its keys one by one: 200,000 samples with 16 / 1,000 / 10,000 keys take 0.06 / 0.15 / 1.09 s (asammdf 0.05 / 0.19 / 1.34 s). Not worth a finding.
