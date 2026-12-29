import { createHash } from 'node:crypto'
import { readFileSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { customizationHash, readSource } from '../sing-box/source.mjs'

// Level 19 saves about 10% over 10; the decoder's window grows from 4 to 8 MiB.
const compressionLevel = 19
const sha256 = bytes => createHash('sha256').update(bytes).digest('hex')

export const wintunFiles = ['wintun.dll', 'wintun-license.txt']

export function wintunHashes(directory) {
  return Object.fromEntries(wintunFiles.map(name => {
    const bytes = readFileSync(join(directory, name))
    if (!bytes.length) throw new Error(`Empty Wintun resource: ${name}`)
    return [name, sha256(bytes)]
  }))
}

export function packKernel(bytes, build) {
  if (bytes.length === 0) throw new Error('Cannot package an empty kernel')
  const compressed = Bun.zstdCompressSync(bytes, { level: compressionLevel })
  return {
    compressed,
    metadata: {
      schema_version: 1,
      ...build,
      binary: { bytes: bytes.length, sha256: sha256(bytes) },
      compression: {
        format: 'zstd', level: compressionLevel, bytes: compressed.length,
        sha256: sha256(compressed), bun_version: Bun.version,
      },
    },
  }
}

export function writePackedKernel(base, packed) {
  writeFileSync(`${base}.zst`, packed.compressed)
  writeFileSync(`${base}.meta.json`, `${JSON.stringify(packed.metadata, null, 2)}\n`)
}

if (import.meta.main) {
  const [, , path, target] = process.argv
  if (!path || !['amd64', 'arm64', 'windows-amd64'].includes(target)) {
    throw new Error('Usage: bun pack-kernel.mjs <binary> <amd64|arm64|windows-amd64>')
  }
  const source = readSource()
  const packed = packKernel(readFileSync(path), {
    name: 'harbor-kernel',
    target,
    ...source,
    ...(target === 'windows-amd64' && { wintun: wintunHashes(dirname(path)) }),
    command: './cmd/harbor-kernel',
    cgo_enabled: false,
    trimpath: true,
    ldflags: `-s -w -buildid= -X github.com/sagernet/sing-box/constant.Version=${source.version}`,
    customization_sha256: customizationHash(),
  })
  writePackedKernel(path, packed)
  console.log(`Packed ${target}: ${packed.metadata.binary.bytes} -> ${packed.compressed.length} bytes`)
}
