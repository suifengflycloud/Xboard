import { spawn } from 'node:child_process'
import fs from 'node:fs'
import { createRequire } from 'node:module'
import os from 'node:os'
import path from 'node:path'

const LOCAL_API_BASE = 'http://localhost:5174'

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
  env.VITE_XB_REGISTER_MODE = 'confirm'
  env.XB_API_BASE = env.XB_API_BASE || LOCAL_API_BASE
  tauriArgs = ['dev', ...rest]
  console.log(`[Xboard] 启动开发环境（本地服务）: ${env.XB_API_BASE}`)
} else if (cmd === 'pro' || cmd === 'prod') {
  env.VITE_XB_REGISTER_MODE = 'email'
  // 隐私：不再内置官方线上地址，pro 模式必须显式指定自己的后台地址。
  if (!env.XB_API_BASE || !env.XB_API_BASE.trim()) {
    console.error('[Xboard] pro 模式需要显式指定 XB_API_BASE，例如：XB_API_BASE=https://your-xboard.example.com npm run tauri pro')
    process.exit(1)
  }
  tauriArgs = ['dev', ...rest]
  console.log(`[Xboard] 启动线上联调环境: ${env.XB_API_BASE}`)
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
