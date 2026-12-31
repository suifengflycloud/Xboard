import { defineStore } from 'pinia'
import { ref } from 'vue'
import {
  githubDevicePoll,
  githubDeviceStart,
  githubGetAccount,
  githubGetClientId,
  githubLoginToken,
  githubLogout,
  githubSetClientId,
  githubSyncGetConfig,
  githubSyncRun,
  githubSyncSetConfig,
  type GithubSyncConfig,
  type GithubSyncSummary,
  type GithubUser,
} from '@/api'

/**
 * GitHub 账号（Device Flow / PAT 登录）与私有仓库加密同步状态。
 * AI 配置与 API Key 不参与同步，只保存在本机。
 */
export const useGithubStore = defineStore('github', () => {
  const account = ref<GithubUser | null>(null)
  const clientId = ref('')
  const config = ref<GithubSyncConfig>({
    repo: '',
    branch: 'main',
    path: 'xboard',
    has_passphrase: false,
    last_sync: '',
  })
  const initialized = ref(false)
  const syncing = ref(false)
  const lastResult = ref<GithubSyncSummary | null>(null)

  async function init() {
    try {
      account.value = await githubGetAccount()
    } catch {
      account.value = null
    }
    try {
      clientId.value = await githubGetClientId()
    } catch {
      clientId.value = ''
    }
    try {
      config.value = await githubSyncGetConfig()
    } catch {
      /* ignore */
    }
    initialized.value = true
  }

  async function refreshAccount() {
    try {
      account.value = await githubGetAccount()
    } catch {
      /* ignore */
    }
    return account.value
  }

  async function saveClientId(id: string) {
    clientId.value = await githubSetClientId(id)
    return clientId.value
  }

  async function startDevice(clientIdOverride?: string) {
    return githubDeviceStart(clientIdOverride || null)
  }

  async function pollDevice(deviceCode: string, clientIdOverride?: string) {
    const res = await githubDevicePoll(clientIdOverride || null, deviceCode)
    if (res.status === 'ok' && res.user) {
      account.value = res.user
    }
    return res
  }

  async function loginWithToken(token: string) {
    account.value = await githubLoginToken(token)
    return account.value
  }

  async function logout() {
    await githubLogout()
    account.value = null
  }

  async function refreshConfig() {
    config.value = await githubSyncGetConfig()
    return config.value
  }

  async function saveConfig(repo: string, branch: string, path: string) {
    config.value = await githubSyncSetConfig(repo, branch, path)
    return config.value
  }

  async function runSync(passphrase?: string) {
    syncing.value = true
    try {
      lastResult.value = await githubSyncRun(passphrase || null)
      await refreshConfig()
      return lastResult.value
    } finally {
      syncing.value = false
    }
  }

  return {
    account,
    clientId,
    config,
    initialized,
    syncing,
    lastResult,
    init,
    refreshAccount,
    saveClientId,
    startDevice,
    pollDevice,
    loginWithToken,
    logout,
    refreshConfig,
    saveConfig,
    runSync,
  }
})
