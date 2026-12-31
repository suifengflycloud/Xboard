import { spawn } from 'node:child_process'
import fs from 'node:fs'
import { createRequire } from 'node:module'
import os from 'node:os'
import path from 'node:path'

const rawArgs = process.argv.slice(2)
const [cmd, ...rest] = rawArgs

// 兼容：IDE / 终端进程可能沿用安装 Rust 之前的环境变量（PATH 中没有 ~/.cargo/bin），
// 会把 Tauri CLI 卡在 “failed to get cargo metadata: program not found”。
// 这里主动把 rustup / cargo 目录补进子进程环境，无需重启 IDE 或修改系统 PATH。
function ensureCargoOnPath(targetEnv) {
  const cargoBin = path.join(os.homedir(), '.cargo', 'bin')
  const cargoExe = path.join(cargoBin, process.platform === 'win32' ? 'cargo.exe' : 'cargo')
  if (!fs.existsSync(cargoExe)) return
  const pathKey = Object.keys(targetEnv).find((key) => key.toUpperCase() === 'PATH') || 'PATH'
  const current = targetEnv[pathKey] || ''
  const normalize = (value) => value.replace(/[\\/]+$/, '').toLowerCase()
  const entries = current.split(path.delimiter).filter(Boolean)
  if (!entries.some((entry) => normalize(entry) === normalize(cargoBin))) {
    targetEnv[pathKey] = current ? `${cargoBin}${path.delimiter}${current}` : cargoBin
  }
  if (!targetEnv.CARGO) targetEnv.CARGO = cargoExe
}

const env = { ...process.env }
ensureCargoOnPath(env)
let tauriArgs = rawArgs

if (cmd === 'dev') {
  tauriArgs = ['dev', ...rest]
  console.log('[Xboard] 启动桌面应用开发模式（Vite + Tauri）')
}

const require = createRequire(import.meta.url)
const cliPkg = require.resolve('@tauri-apps/cli/package.json')
const tauriEntry = path.join(path.dirname(cliPkg), 'tauri.js')

const child = spawn(process.execPath, [tauriEntry, ...tauriArgs], {
  stdio: 'inherit',
  env,
})

child.on('exit', (code, signal) => {
  if (signal) {
    process.kill(process.pid, signal)
    return
  }
  process.exit(code ?? 0)
})
