import { zstdDecompressSync } from 'node:zlib'
import { createHash } from 'node:crypto'
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { customizationHash, readSource } from '../sing-box/source.mjs'
import { wintunFiles, wintunHashes } from './pack-kernel.mjs'

const linuxTargets = { amd64: ['x86_64-unknown-linux-musl', 62], arm64: ['aarch64-unknown-linux-musl', 183] }
const kernelArtifacts = { amd64: 'sing-box-amd64', arm64: 'sing-box-arm64', 'windows-amd64': 'sing-box-windows-amd64.exe' }
const ruleFiles = ['geoip-cn.srs', 'geosite-geolocation-cn.srs']
const windowsPeMachines = new Set([0x014c, 0x8664])
const zstdMagic = Buffer.from([0x28, 0xb5, 0x2f, 0xfd])

export const WINDOWS_INSTALLER_ASSET = 'harbor-windows-amd64-setup.exe'
export const LINUX_ASSETS = Object.keys(linuxTargets).map(target => `harbor-linux-${target}`)
export const RELEASE_ASSETS = [...LINUX_ASSETS, WINDOWS_INSTALLER_ASSET]
export const RELEASE_UPLOAD_FILES = RELEASE_ASSETS.flatMap(name => [name, `${name}.sha256`])

export const AI_COMPANION_ASSETS = [
  'harbor-ai-linux-amd64-glibc.zst',
  'harbor-ai-linux-amd64-musl.zst',
  'harbor-ai-linux-arm64-glibc.zst',
  'harbor-ai-linux-arm64-musl.zst',
  'harbor-ai-windows-amd64.exe.zst',
]
export const AI_COMPANION_UPLOAD_FILES = AI_COMPANION_ASSETS.flatMap(name => [name, `${name}.sha256`])

const sha256 = bytes => createHash('sha256').update(bytes).digest('hex')
const checksumLine = (name, digest) => `${digest}  ${name}\n`
const json = path => JSON.parse(readFileSync(path, 'utf8'))
const writeJson = (path, data) => writeFileSync(path, `${JSON.stringify(data, null, 2)}\n`)
const ensure = (condition, message) => { if (!condition) throw new Error(message) }

export function version(root = '.') {
  const value = Bun.TOML.parse(readFileSync(join(root, 'Cargo.toml'), 'utf8')).workspace.package.version
  ensure(/^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.test(value), 'Expected workspace version X.Y.Z')
  return value
}

function validateKernelMetadata(metadata, target) {
  ensure(Object.hasOwn(kernelArtifacts, target), `Unsupported target: ${target}`)
  ensure(metadata?.schema_version === 1 && metadata.name === 'harbor-kernel' && !metadata.test_stub, 'Real kernel required')
  ensure(metadata.target === target, 'Kernel target mismatch')
  for (const [key, value] of Object.entries(readSource())) {
    ensure(JSON.stringify(metadata[key]) === JSON.stringify(value), `Stale kernel ${key}`)
  }
  ensure(metadata.customization_sha256 === customizationHash(), 'Stale kernel customization')
  if (target === 'windows-amd64') {
    ensure(wintunFiles.every(name => /^[a-f0-9]{64}$/.test(metadata.wintun?.[name])), 'Missing Wintun checksums')
  }
}

export function validateKernel(directory, target) {
  ensure(Object.hasOwn(kernelArtifacts, target), `Unsupported target: ${target}`)
  const base = join(directory, kernelArtifacts[target])
  const metadata = json(`${base}.meta.json`)
  validateKernelMetadata(metadata, target)
  if (target === 'windows-amd64') {
    const hashes = wintunHashes(directory)
    ensure(wintunFiles.every(name => hashes[name] === metadata.wintun[name]), 'Wintun checksum mismatch')
  }
  const bytes = readFileSync(`${base}.zst`)
  ensure(bytes.length === metadata.compression.bytes && sha256(bytes) === metadata.compression.sha256, 'Kernel package checksum mismatch')
  return metadata
}

export function recordRules(directory, geoip, direct) {
  ensure([geoip, direct].every(ref => /^[a-f0-9]{40}$/.test(ref)), 'Rule sources must be pinned commits')
  writeJson(join(directory, 'rules.meta.json'), {
    sources: { 'sing-geoip': geoip, 'v2ray-rules-dat': direct },
    files: Object.fromEntries(ruleFiles.map(name => [name, sha256(readFileSync(join(directory, name)))])),
  })
}

function validateRuleMetadata(rules) {
  ensure(['sing-geoip', 'v2ray-rules-dat'].every(name => /^[a-f0-9]{40}$/.test(rules?.sources?.[name])), 'Missing rule source commits')
  ensure(ruleFiles.every(name => /^[a-f0-9]{64}$/.test(rules?.files?.[name])), 'Missing rule checksums')
}

function validateRules(directory) {
  const rules = json(join(directory, 'rules.meta.json'))
  validateRuleMetadata(rules)
  for (const name of ruleFiles) {
    const bytes = readFileSync(join(directory, name))
    ensure(bytes.length > 0 && sha256(bytes) === rules.files[name], `Rule checksum mismatch: ${name}`)
  }
  return rules
}

export function validateResources(root, target) {
  const directory = join(root, 'embedded')
  validateKernel(directory, target)
  return validateRules(directory)
}

function validateElfBinary(path, target, bytes = readFileSync(path)) {
  ensure(bytes.length >= 64 && bytes.subarray(0, 4).equals(Buffer.from([0x7f, 0x45, 0x4c, 0x46]))
    && bytes[4] === 2 && bytes[5] === 1 && bytes.readUInt16LE(18) === linuxTargets[target][1], `Expected ${target} ELF binary: ${path}`)
  return bytes
}

function validateWindowsInstaller(path, bytes = readFileSync(path), machines = windowsPeMachines) {
  ensure(bytes.length >= 64 && bytes[0] === 0x4d && bytes[1] === 0x5a, `Expected Windows PE installer: ${path}`)
  const peOffset = bytes.readUInt32LE(0x3c)
  ensure(peOffset + 6 <= bytes.length
    && bytes.subarray(peOffset, peOffset + 4).equals(Buffer.from([0x50, 0x45, 0x00, 0x00]))
    && machines.has(bytes.readUInt16LE(peOffset + 4)), `Expected Windows PE installer: ${path}`)
  return bytes
}

function validateZstdArchive(path, name) {
  const bytes = readFileSync(path)
  ensure(bytes.length >= 16 && bytes.subarray(0, 4).equals(zstdMagic), `Expected Zstd archive: ${path}`)
  ensure(bytes.length <= 160 * 1024 * 1024, 'Companion archive exceeds installer limit')
  const binary = zstdDecompressSync(bytes, { maxOutputLength: 256 * 1024 * 1024 })
  if (name.includes('windows')) {
    validateWindowsInstaller(path, binary, new Set([0x8664]))
  } else {
    const [, , , arch, variant] = name.replace(/\.zst$/, '').split('-')
    validateElfBinary(path, arch, binary)
    // Check the ELF interpreter (PT_INTERP), not strings in the bundled JS.
    const offset = Number(binary.readBigUInt64LE(32))
    const size = binary.readUInt16LE(54)
    const count = binary.readUInt16LE(56)
    ensure(size >= 56 && offset + size * count <= binary.length, 'Invalid ELF program headers')
    let loader = ''
    for (let i = 0; i < count; i++) {
      const pos = offset + size * i
      if (binary.readUInt32LE(pos) !== 3) continue
      const start = Number(binary.readBigUInt64LE(pos + 8))
      const len = Number(binary.readBigUInt64LE(pos + 32))
      ensure(len > 1 && len < 512 && start + len <= binary.length, 'Invalid ELF interpreter')
      loader = binary.toString('ascii', start, start + len - 1)
    }
    ensure(loader.includes(variant === 'musl' ? '/ld-musl-' : '/ld-linux-'), 'Unexpected companion runtime for ' + name)
  }
  return bytes
}

function validateStagedAsset(directory, name, entry) {
  const assetPath = join(directory, name)
  const bytes = name === WINDOWS_INSTALLER_ASSET
    ? validateWindowsInstaller(assetPath)
    : AI_COMPANION_ASSETS.includes(name)
      ? validateZstdArchive(assetPath, name)
      : validateElfBinary(assetPath, name.replace('harbor-linux-', ''))
  ensure(bytes.length === entry?.bytes && sha256(bytes) === entry?.sha256, `Staged asset changed: ${name}`)
  ensure(readFileSync(join(directory, `${name}.sha256`), 'utf8') === checksumLine(name, entry.sha256), `Staged checksum changed: ${name}.sha256`)
}

export function stageAiCompanion(directory, name, sourcePath) {
  ensure(AI_COMPANION_ASSETS.includes(name), `Unsupported AI companion asset: ${name}`)
  const bytes = validateZstdArchive(sourcePath, name)
  mkdirSync(directory, { recursive: true })
  const destPath = join(directory, name)
  if (resolve(sourcePath) !== resolve(destPath)) {
    copyFileSync(sourcePath, destPath)
  }
  const digest = sha256(bytes)
  writeFileSync(join(directory, `${name}.sha256`), checksumLine(name, digest))
  return { bytes: bytes.length, sha256: digest }
}

function resolveWindowsInstallerPath(root, explicitPath) {
  if (explicitPath) return explicitPath
  const nsisDir = join(root, 'target', 'release', 'bundle', 'nsis')
  const installers = readdirSync(nsisDir).filter(name => name.endsWith('.exe')).sort()
  ensure(installers.length === 1, `Expected 1 NSIS installer under ${nsisDir}, found ${installers.length}`)
  return join(nsisDir, installers[0])
}

export function stageLinuxRelease(root, directory, commit, tag) {
  ensure(/^[a-f0-9]{40}$/.test(commit) && tag === `v${version(root)}`, 'Release identity mismatch')
  const rules = validateRules(join(root, 'embedded'))
  const kernels = {}, files = {}
  mkdirSync(directory, { recursive: true })
  for (const [target, [triple]] of Object.entries(linuxTargets)) {
    kernels[target] = validateKernel(join(root, 'embedded'), target)
    const binary = join(root, 'target', triple, 'release', 'harbor-cli')
    const bytes = validateElfBinary(binary, target)
    const name = `harbor-linux-${target}`
    copyFileSync(binary, join(directory, name))
    files[name] = { bytes: bytes.length, sha256: sha256(bytes) }
    writeFileSync(join(directory, `${name}.sha256`), checksumLine(name, files[name].sha256))
  }
  writeJson(join(directory, 'linux-manifest.json'), {
    schema_version: 3, platform: 'linux', commit, tag, files, kernels, rules,
  })
  verifyPartial(directory, 'linux', commit, tag)
}

export function stageWindowsRelease(root, directory, commit, tag, installerPath) {
  ensure(/^[a-f0-9]{40}$/.test(commit) && tag === `v${version(root)}`, 'Release identity mismatch')
  const rules = validateRules(join(root, 'embedded'))
  const kernels = { 'windows-amd64': validateKernel(join(root, 'embedded'), 'windows-amd64') }
  const sourcePath = resolveWindowsInstallerPath(root, installerPath)
  const bytes = validateWindowsInstaller(sourcePath)
  mkdirSync(directory, { recursive: true })
  copyFileSync(sourcePath, join(directory, WINDOWS_INSTALLER_ASSET))
  const files = { [WINDOWS_INSTALLER_ASSET]: { bytes: bytes.length, sha256: sha256(bytes) } }
  writeFileSync(join(directory, `${WINDOWS_INSTALLER_ASSET}.sha256`), checksumLine(WINDOWS_INSTALLER_ASSET, files[WINDOWS_INSTALLER_ASSET].sha256))
  writeJson(join(directory, 'windows-manifest.json'), {
    schema_version: 3, platform: 'windows', commit, tag, files, kernels, rules,
  })
  verifyPartial(directory, 'windows', commit, tag)
}

function verifyPartial(directory, platform, commit, tag) {
  const manifest = json(join(directory, `${platform}-manifest.json`))
  ensure(manifest.schema_version === 3 && manifest.platform === platform && manifest.commit === commit && manifest.tag === tag,
    `Staged ${platform} release does not match HEAD/version or format; rebuild it`)
  validateRuleMetadata(manifest.rules)
  const expectedAssets = platform === 'linux' ? LINUX_ASSETS : [WINDOWS_INSTALLER_ASSET]
  const expectedKernels = platform === 'linux' ? Object.keys(linuxTargets) : ['windows-amd64']
  ensure(JSON.stringify(Object.keys(manifest.files).sort()) === JSON.stringify([...expectedAssets].sort()), `Incomplete ${platform} manifest`)
  for (const target of expectedKernels) validateKernelMetadata(manifest.kernels[target], target)
  for (const name of expectedAssets) validateStagedAsset(directory, name, manifest.files[name])
  return manifest
}

export function assembleRelease(directory, commit, tag, options = {}) {
  const requireAi = Boolean(options?.requireAi)
  const linux = verifyPartial(directory, 'linux', commit, tag)
  const windows = verifyPartial(directory, 'windows', commit, tag)
  ensure(JSON.stringify(linux.rules.sources) === JSON.stringify(windows.rules.sources),
    'Rule sources differ between Linux and Windows builds; rebuild with pinned refs')

  const presentCompanions = AI_COMPANION_ASSETS.filter(name => existsSync(join(directory, name)))
  let companionFiles
  if (requireAi || presentCompanions.length > 0) {
    ensure(
      presentCompanions.length === AI_COMPANION_ASSETS.length,
      `Incomplete AI companion asset set (${presentCompanions.length}/${AI_COMPANION_ASSETS.length})`,
    )
    companionFiles = {}
    for (const name of AI_COMPANION_ASSETS) {
      const bytes = validateZstdArchive(join(directory, name), name)
      const digest = sha256(bytes)
      companionFiles[name] = { bytes: bytes.length, sha256: digest }
      ensure(
        readFileSync(join(directory, `${name}.sha256`), 'utf8') === checksumLine(name, digest),
        `Staged checksum changed: ${name}.sha256`,
      )
    }
  }

  const manifest = {
    schema_version: 3,
    commit,
    tag,
    files: { ...linux.files, ...windows.files },
    ...(companionFiles ? { companion_files: companionFiles } : {}),
    kernels: { ...linux.kernels, ...windows.kernels },
    rules: linux.rules,
  }
  writeJson(join(directory, 'release-manifest.json'), manifest)
  rmSync(join(directory, 'linux-manifest.json'))
  rmSync(join(directory, 'windows-manifest.json'))
  verifyRelease(directory, commit, tag, { requireAi })
}

export function verifyRelease(directory, commit, tag, options = {}) {
  const requireAi = Boolean(options?.requireAi)
  const manifest = json(join(directory, 'release-manifest.json'))
  ensure(manifest.schema_version === 3 && manifest.commit === commit && manifest.tag === tag,
    'Staged release does not match HEAD/version or format; rebuild it')
  ensure(JSON.stringify(Object.keys(manifest.files).sort()) === JSON.stringify([...RELEASE_ASSETS].sort()), 'Incomplete release manifest')
  validateRuleMetadata(manifest.rules)
  for (const target of Object.keys(kernelArtifacts)) {
    validateKernelMetadata(manifest.kernels[target], target)
  }
  for (const name of RELEASE_ASSETS) {
    validateStagedAsset(directory, name, manifest.files[name])
  }
  if (requireAi || manifest.companion_files) {
    ensure(
      manifest.companion_files
        && JSON.stringify(Object.keys(manifest.companion_files).sort()) === JSON.stringify([...AI_COMPANION_ASSETS].sort()),
      'Incomplete AI companion manifest',
    )
    for (const name of AI_COMPANION_ASSETS) {
      validateStagedAsset(directory, name, manifest.companion_files[name])
    }
  }
  return manifest
}

export function releaseUploadFiles(directory) {
  if (!directory) return RELEASE_UPLOAD_FILES
  const manifestPath = join(directory, 'release-manifest.json')
  if (existsSync(manifestPath)) {
    const manifest = json(manifestPath)
    if (manifest.companion_files) {
      return [...RELEASE_UPLOAD_FILES, ...AI_COMPANION_UPLOAD_FILES]
    }
  }
  return RELEASE_UPLOAD_FILES
}

export function formatReleaseSummary(directory, releaseUrl = '') {
  const manifest = json(join(directory, 'release-manifest.json'))
  const mb = bytes => `${(bytes / (1024 * 1024)).toFixed(2)} MB`
  const lines = [
    `## Harbor ${manifest.tag}`,
    '',
    `- **Commit**: \`${manifest.commit}\``,
    `- **sing-box Kernel**: \`${manifest.kernels.amd64.version}\` (\`${manifest.kernels.amd64.revision.slice(0, 12)}\`)`,
    `- **Geo Rules**: \`sing-geoip@${manifest.rules.sources['sing-geoip'].slice(0, 12)}\`, \`v2ray-rules-dat@${manifest.rules.sources['v2ray-rules-dat'].slice(0, 12)}\``,
  ]
  if (releaseUrl) lines.push(`- **Release**: ${releaseUrl}`)
  lines.push('', '| Asset | Size | SHA-256 |', '| --- | ---: | --- |')
  for (const name of RELEASE_ASSETS) {
    const info = manifest.files[name]
    lines.push(`| \`${name}\` | ${mb(info.bytes)} | \`${info.sha256}\` |`)
  }
  if (manifest.companion_files) {
    lines.push('', '### Built-in AI Companion Engines (Optional On-Demand)', '', '| Asset | Size | SHA-256 |', '| --- | ---: | --- |')
    for (const name of AI_COMPANION_ASSETS) {
      const info = manifest.companion_files[name]
      lines.push(`| \`${name}\` | ${mb(info.bytes)} | \`${info.sha256}\` |`)
    }
  }
  return `${lines.join('\n')}\n`
}

if (import.meta.main) {
  try {
    const rawArgs = process.argv.slice(2)
    const requireAi = rawArgs.includes('--require-ai')
    const [command, ...args] = rawArgs.filter(arg => arg !== '--require-ai')
    switch (command) {
      case 'resources': validateResources('.', args[0]); break
      case 'rules': recordRules(...args); break
      case 'stage-linux': stageLinuxRelease('.', ...args); break
      case 'stage-windows': stageWindowsRelease('.', ...args); break
      case 'stage-ai': stageAiCompanion(...args); break
      case 'assemble': assembleRelease(args[0], args[1], args[2], { requireAi }); break
      case 'verify': verifyRelease(args[0], args[1], args[2], { requireAi }); break
      case 'assets': console.log(releaseUploadFiles(args[0]).join('\n')); break
      case 'summary': process.stdout.write(formatReleaseSummary(...args)); break
      case 'version': {
        if (args.length === 0) { console.log(version()); break }
        ensure(args.length === 1 && /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.test(args[0]), 'Expected version X.Y.Z')
        const current = version()
        ensure(current !== args[0], `Already at ${current}`)
        const manifest = readFileSync('Cargo.toml', 'utf8').replace(/(\[workspace\.package\][\s\S]*?^version = ")[^"]+("$)/m, `$1${args[0]}$2`)
        ensure(Bun.TOML.parse(manifest).workspace.package.version === args[0], 'Workspace version update failed')
        writeFileSync('Cargo.toml', manifest)
        if (existsSync('ai-agent/package.json')) {
          const aiPkg = json('ai-agent/package.json')
          aiPkg.version = args[0]
          writeJson('ai-agent/package.json', aiPkg)
        }
        break
      }
      default: throw new Error(`Unknown artifact command: ${command}`)
    }
  } catch (error) {
    console.error(`artifacts: ${error.message}`)
    process.exitCode = 1
  }
}
