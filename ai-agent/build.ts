import { createHash } from "node:crypto";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { basename, dirname, resolve } from "node:path";
import { zstdCompressSync } from "node:zlib";

function parseArg(flag: string): string | undefined {
  const idx = process.argv.indexOf(flag);
  if (idx >= 0 && idx + 1 < process.argv.length) {
    return process.argv[idx + 1];
  }
  return undefined;
}

const isWindows = process.platform === "win32";
const defaultOutName = isWindows ? "harbor-ai.exe" : "harbor-ai";
const outPath = resolve(parseArg("--outfile") ?? resolve(import.meta.dir, "dist", defaultOutName));
const zstOutArg = parseArg("--zst-out");
const compressZstd = process.argv.includes("--zst") || Boolean(zstOutArg);
const zstdLevel = Number(parseArg("--zst-level") ?? "19");

await mkdir(dirname(outPath), { recursive: true });

const compileArgs = [
  "build",
  resolve(import.meta.dir, "src/main.ts"),
  "--compile",
  "--aot",
  "--trim",
  "--no-compile-function-source",
  "--outfile",
  outPath,
];

if (isWindows) {
  compileArgs.push("--windows-hide-console");
}

console.log(`[harbor-ai] Compiling native AoT binary -> ${outPath}`);
const proc = Bun.spawn([process.execPath, ...compileArgs], {
  cwd: import.meta.dir,
  stdout: "inherit",
  stderr: "inherit",
});
const exitCode = await proc.exited;
if (exitCode !== 0) {
  process.exit(exitCode);
}

if (compressZstd) {
  const zstPath = zstOutArg ? resolve(zstOutArg) : `${outPath}.zst`;
  await mkdir(dirname(zstPath), { recursive: true });
  const shaPath = `${zstPath}.sha256`;
  console.log(`[harbor-ai] Compressing ${basename(outPath)} with Zstd (level ${zstdLevel})...`);
  const rawBytes = await readFile(outPath);
  const compressed = zstdCompressSync(rawBytes, {
    params: {
      // ZSTD_c_compressionLevel = 100
      [100]: zstdLevel,
    },
  });
  await writeFile(zstPath, compressed);
  const digest = createHash("sha256").update(compressed).digest("hex");
  await writeFile(shaPath, `${digest}  ${basename(zstPath)}\n`, "utf8");
  console.log(
    `[harbor-ai] Wrote ${basename(zstPath)} (${(compressed.byteLength / (1024 * 1024)).toFixed(2)} MiB) + ${basename(shaPath)}`,
  );
}
