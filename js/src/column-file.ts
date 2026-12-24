import { randomUUID } from "node:crypto";
import * as fs from "node:fs";
import * as path from "node:path";
import { toColumnOrientedStream, type ColumnOptions, type ColumnReport } from "./column";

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
  const target = resolveLinks(outputPath);
  const existing = fs.statSync(target, { throwIfNoEntry: false });
  if (existing && !existing.isFile()) {
    // A device or a pipe cannot be replaced (a directory fails here).
    return withFile(target, "w", (output) => convert(inputPath, output, options));
  }
  if (existing) fs.accessSync(target, fs.constants.W_OK);
  // Without the right to create or replace files in the directory, an existing
  // file is overwritten in place, unless it is the input.
  const mayOverwrite = (e: unknown) => {
    const code = (e as NodeJS.ErrnoException).code;
    if (!existing || (code !== "EACCES" && code !== "EPERM") || process.platform === "win32") return false;
    const input = fs.statSync(inputPath);
    return input.dev !== existing.dev || input.ino !== existing.ino;
  };

  let temp: string;
  try {
    temp = createTemp(path.dirname(target));
  } catch (e) {
    if (!mayOverwrite(e)) throw e;
    return withFile(target, "w", (output) => convert(inputPath, output, options));
  }
  try {
    const report = withFile(temp, "r+", (output) => convert(inputPath, output, options));
    if (existing) {
      try {
        fs.chownSync(temp, existing.uid, existing.gid);
      } catch {
        // Only a privileged process may give a file away.
      }
      fs.chmodSync(temp, existing.mode);
    }
    try {
      fs.renameSync(temp, target);
    } catch (e) {
      if (!mayOverwrite(e)) throw e;
      fs.copyFileSync(temp, target);
    }
    return report;
  } finally {
    fs.rmSync(temp, { force: true });
  }
}

/** The file `file` names once every symbolic link is followed; it need not exist. */
function resolveLinks(file: string): string {
  for (let i = 0; i < 40; i++) {
    let link: string;
    try {
      link = fs.readlinkSync(file);
    } catch {
      return file;
    }
    file = path.resolve(path.dirname(file), link);
  }
  throw new Error(`too many symbolic links at '${file}'`);
}

/** Create an empty file with an unused name in `dir`. */
function createTemp(dir: string): string {
  // Worker threads share the process id, so the name is random.
  const temp = path.join(dir, `.mf4-rs-${randomUUID()}.tmp`);
  fs.closeSync(fs.openSync(temp, "wx"));
  return temp;
}

function withFile<T>(file: string, flags: string, use: (fd: number) => T): T {
  const fd = fs.openSync(file, flags);
  try {
    return use(fd);
  } finally {
    fs.closeSync(fd);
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
