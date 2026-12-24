import * as fs from "node:fs";
import * as path from "node:path";
import { toColumnOrientedStream, type ColumnOptions, type ColumnReport } from "./column";

let tempCounter = 0;

/**
 * Convert the MDF file at `inputPath` into a column-oriented file at
 * `outputPath`, streaming with synchronous file I/O so neither file is loaded
 * into memory. Node only.
 *
 * The output is written to a temporary file in its directory and renamed when
 * it is complete, so `outputPath` may be the input itself (also through a
 * link), and a failed conversion leaves an existing output file as it was.
 */
export async function toColumnOrientedFile(
  inputPath: string,
  outputPath: string,
  options?: ColumnOptions,
): Promise<ColumnReport> {
  // Replace the file a symbolic link names, not the link.
  let target = outputPath;
  let mode: number | undefined;
  if (fs.existsSync(outputPath)) {
    target = fs.realpathSync(outputPath);
    fs.accessSync(target, fs.constants.W_OK);
    mode = fs.statSync(target).mode;
  }
  const temp = path.join(path.dirname(target), `.mf4-rs-${process.pid}-js${tempCounter++}.tmp`);
  const output = fs.openSync(temp, "wx");
  try {
    let report: ColumnReport;
    try {
      report = convert(inputPath, output, options);
    } finally {
      fs.closeSync(output);
    }
    if (mode !== undefined) fs.chmodSync(temp, mode);
    fs.renameSync(temp, target);
    return report;
  } catch (e) {
    fs.rmSync(temp, { force: true });
    throw e;
  }
}

function convert(inputPath: string, output: number, options?: ColumnOptions): ColumnReport {
  const input = fs.openSync(inputPath, "r");
  try {
    return toColumnOrientedStream(
      {
        size: fs.fstatSync(input).size,
        read(offset, length) {
          const buf = new Uint8Array(length);
          let done = 0;
          while (done < length) {
            const n = fs.readSync(input, buf, done, length - done, offset + done);
            if (n === 0) throw new Error(`unexpected end of ${inputPath} at ${offset + done}`);
            done += n;
          }
          return buf;
        },
      },
      (offset, bytes) => {
        let done = 0;
        while (done < bytes.length) {
          done += fs.writeSync(output, bytes, done, bytes.length - done, offset + done);
        }
      },
      options,
    );
  } finally {
    fs.closeSync(input);
  }
}
