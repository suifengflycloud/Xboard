<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from 'vue'
import { FlashOutline, PersonOutline } from '@vicons/ionicons5'
import { NButton, NIcon, NInput, NModal, useMessage } from 'naive-ui'
import { open } from '@tauri-apps/plugin-shell'
import { useGithubStore } from '@/stores/github'
import AccountCenter from '@/components/AccountCenter.vue'

defineProps<{ compact?: boolean }>()

const gh = useGithubStore()
const message = useMessage()

const authOpen = ref(false)
const centerOpen = ref(false)
const mode = ref<'device' | 'token'>('device')
const clientIdInput = ref('')
const starting = ref(false)
const deviceCode = ref('')
const userCode = ref('')
const verifyUrl = ref('https://github.com/login/device')
const pollStatus = ref('')
let pollTimer: number | null = null
let pollIntervalMs = 5000
let pollErrors = 0
const tokenInput = ref('')
const tokenBusy = ref(false)

const initial = computed(() => (gh.account?.name || gh.account?.login || '?').slice(0, 1).toUpperCase())
const loggedIn = computed(() => Boolean(gh.account))

function stopPoll() {
  if (pollTimer != null) {
    window.clearTimeout(pollTimer)
    pollTimer = null
  }
}

watch(authOpen, (show) => {
  if (!show) {
    stopPoll()
    deviceCode.value = ''
    userCode.value = ''
    pollStatus.value = ''
    tokenInput.value = ''
    starting.value = false
    tokenBusy.value = false
  } else {
    clientIdInput.value = gh.clientId || ''
  }
})

onUnmounted(stopPoll)

function openAccount() {
  if (loggedIn.value) {
    centerOpen.value = true
    return
  }
  mode.value = 'device'
  authOpen.value = true
}

async function copyCode() {
  try {
    await navigator.clipboard.writeText(userCode.value)
    message.success('授权码已复制')
  } catch {
    message.warning('复制失败，请手动选择授权码复制')
  }
}

async function openVerify() {
  try {
    await open(verifyUrl.value)
  } catch (e) {
    message.warning(`无法自动打开浏览器，请手动访问 ${verifyUrl.value}`)
  }
}

function schedulePoll(code: string) {
  stopPoll()
  pollTimer = window.setTimeout(() => void pollOnce(code), pollIntervalMs)
}

async function pollOnce(code: string) {
  if (!authOpen.value || !code) return
  let res
  try {
    res = await gh.pollDevice(code, clientIdInput.value.trim() || undefined)
  } catch (e) {
    // 临时网络错误或接口抖动：不要停止轮询，退避重试几次（避免授权已完成却拿不到结果）
    pollErrors += 1
    const msg = e instanceof Error ? e.message : String(e)
    if (pollErrors <= 6) {
      pollStatus.value = `连接 GitHub 失败，正在重试（${pollErrors}/6）：${msg}`
      schedulePoll(code)
    } else {
      pollStatus.value = `连接 GitHub 失败：${msg}。请检查网络后点击「重新获取授权码」`
    }
    return
  }
  pollErrors = 0
  if (res.status === 'ok') {
    stopPoll()
    authOpen.value = false
    message.success(`GitHub 登录成功：${gh.account?.login || ''}`)
    return
  }
  if (res.status === 'pending') {
    pollStatus.value = '等待浏览器中确认授权…'
    schedulePoll(code)
    return
  }
  if (res.status === 'slow_down') {
    pollIntervalMs += 5000
    pollStatus.value = 'GitHub 要求降低轮询频率，继续等待…'
    schedulePoll(code)
    return
  }
  stopPoll()
  if (res.status === 'expired') pollStatus.value = '授权码已过期，请点击「重新获取授权码」'
  else if (res.status === 'denied') pollStatus.value = '已取消 GitHub 授权'
  else pollStatus.value = res.message || 'GitHub 登录失败，请重试'
}

async function startDevice() {
  if (starting.value) return
  starting.value = true
  pollStatus.value = ''
  pollErrors = 0
  stopPoll()
  try {
    const cid = clientIdInput.value.trim()
    if (cid && cid !== gh.clientId) await gh.saveClientId(cid)
    const res = await gh.startDevice(cid || gh.clientId || undefined)
    deviceCode.value = res.device_code
    userCode.value = res.user_code
    verifyUrl.value = res.verification_uri || 'https://github.com/login/device'
    pollIntervalMs = Math.max(5, res.interval || 5) * 1000
    pollStatus.value = '等待浏览器中确认授权…'
    try {
      await navigator.clipboard.writeText(res.user_code)
    } catch {
      /* ignore */
    }
    try {
      await open(verifyUrl.value)
    } catch {
      /* 用户可手动打开链接 */
    }
    schedulePoll(res.device_code)
  } catch (e) {
    message.error(e instanceof Error ? e.message : String(e))
  } finally {
    starting.value = false
  }
}

async function loginWithToken() {
  if (tokenBusy.value) return
  tokenBusy.value = true
  try {
    const user = await gh.loginWithToken(tokenInput.value)
    authOpen.value = false
    message.success(`GitHub 登录成功：${user.login}`)
  } catch (e) {
    message.error(e instanceof Error ? e.message : String(e))
  } finally {
    tokenBusy.value = false
  }
}

async function logout() {
  await gh.logout()
  centerOpen.value = false
  message.success('已退出 GitHub 登录')
}
</script>

<template>
  <button
    type="button"
    class="account-btn"
    :class="{ on: loggedIn, compact }"
    :title="loggedIn ? `GitHub：${gh.account?.login}` : 'GitHub 登录（可选）'"
    @click="openAccount"
  >
    <span v-if="loggedIn" class="avatar-wrap">
      <span class="avatar">
        <img v-if="gh.account?.avatar_url" :src="gh.account.avatar_url" alt="" class="avatar-img" />
        <template v-else>{{ initial }}</template>
      </span>
    </span>
    <span v-else class="avatar guest">
      <NIcon :size="18"><PersonOutline /></NIcon>
    </span>
    <span v-if="!compact" class="account-name">
      <span class="account-name-text">{{ loggedIn ? gh.account?.name || gh.account?.login : 'GitHub 登录' }}</span>
    </span>
  </button>

  <NModal v-model:show="authOpen" :auto-focus="false" :trap-focus="false" :z-index="4200">
    <div class="auth-card">
      <button type="button" class="auth-close" @click="authOpen = false">×</button>
      <div class="auth-mark">
        <NIcon :size="22"><FlashOutline /></NIcon>
      </div>
      <h2>GitHub 登录</h2>
      <p class="auth-desc">登录 GitHub 后可用于跨设备同步（可选），所有本地功能不登录也能正常使用。</p>

      <div class="seg">
        <button type="button" :class="{ on: mode === 'device' }" @click="mode = 'device'">GitHub 授权登录</button>
        <button type="button" :class="{ on: mode === 'token' }" @click="mode = 'token'">Personal Access Token</button>
      </div>

      <template v-if="mode === 'device'">
        <label class="auth-label">
          OAuth App Client ID
          <span class="auth-hint">首次使用需填写，之后自动记住</span>
        </label>
        <NInput v-model:value="clientIdInput" placeholder="例如 Ov23li..." class="auth-input" />
        <p class="auth-tip">
          在 GitHub → Settings → Developer settings → OAuth Apps 新建应用即可拿到 Client ID（Device Flow 不需要回调地址）。
        </p>

        <template v-if="userCode">
          <div class="device-box">
            <span class="device-label">在浏览器中输入以下授权码</span>
            <strong class="device-code">{{ userCode }}</strong>
            <div class="device-actions">
              <NButton size="small" @click="copyCode">复制授权码</NButton>
              <NButton size="small" type="primary" secondary @click="openVerify">打开授权页面</NButton>
            </div>
            <p class="device-status">{{ pollStatus }}</p>
          </div>
          <NButton block secondary :loading="starting" @click="startDevice">重新获取授权码</NButton>
        </template>
        <NButton v-else class="auth-submit" size="large" type="primary" block :loading="starting" @click="startDevice">
          使用 GitHub 授权登录
        </NButton>
      </template>

      <template v-else>
        <label class="auth-label">Personal Access Token</label>
        <NInput
          v-model:value="tokenInput"
          type="password"
          show-password-on="click"
          placeholder="ghp_... 或 github_pat_..."
          class="auth-input"
          @keyup.enter="loginWithToken"
        />
        <p class="auth-tip">
          Token 只保存在本机加密存储中；建议使用 Fine-grained Token，只授权同步用的私有仓库 Contents 读写权限。
        </p>
        <NButton class="auth-submit" size="large" type="primary" block :loading="tokenBusy" @click="loginWithToken">
          使用 Token 登录
        </NButton>
      </template>
    </div>
  </NModal>

  <AccountCenter v-model:show="centerOpen" @logout="logout" />
</template>

<style scoped>
.account-btn {
  display: flex;
  align-items: center;
  gap: 8px;
  width: 100%;
  border: 0;
  background: transparent;
  padding: 4px;
  cursor: pointer;
  border-radius: 10px;
  color: inherit;
}

.account-btn.compact {
  width: 40px;
  height: 40px;
  justify-content: center;
  padding: 0;
}

.account-btn:hover {
  background: var(--xb-primary-soft);
}

.avatar-wrap {
  position: relative;
  display: inline-flex;
  flex-shrink: 0;
}

.avatar {
  width: 32px;
  height: 32px;
  border-radius: 50%;
  display: flex;
  align-items: center;
  justify-content: center;
  background: var(--xb-primary);
  color: var(--xb-on-primary);
  font-size: 13px;
  font-weight: 700;
  flex-shrink: 0;
  overflow: hidden;
}

.avatar.guest {
  background: var(--xb-primary-soft);
  color: var(--xb-text-secondary);
}

.avatar-img {
  width: 100%;
  height: 100%;
  object-fit: cover;
  display: block;
}

.account-name {
  font-size: 13px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  min-width: 0;
}

.account-name-text {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.auth-card {
  position: relative;
  width: min(440px, 92vw);
  max-height: 92vh;
  overflow-y: auto;
  padding: 28px 32px 24px;
  border-radius: 14px;
  background: var(--xb-surface);
  color: var(--xb-text);
  box-shadow: var(--xb-shadow-lg);
}

.auth-close {
  position: absolute;
  top: 10px;
  right: 14px;
  border: 0;
  background: none;
  font-size: 22px;
  color: var(--xb-text-muted);
  cursor: pointer;
}

.auth-mark {
  width: 44px;
  height: 44px;
  margin: 4px auto 14px;
  border-radius: 12px;
  display: flex;
  align-items: center;
  justify-content: center;
  background: var(--xb-primary);
  color: var(--xb-on-primary);
}

.auth-card h2 {
  margin: 0 0 8px;
  text-align: center;
  font-size: 18px;
  font-weight: 700;
}

.auth-desc {
  margin: 0 0 16px;
  text-align: center;
  font-size: 12.5px;
  line-height: 1.6;
  color: var(--xb-text-muted);
}

.seg {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 6px;
  padding: 4px;
  margin-bottom: 14px;
  border-radius: 10px;
  background: var(--xb-surface-inset);
}

.seg button {
  border: 0;
  background: transparent;
  color: var(--xb-text-secondary);
  font-size: 12.5px;
  padding: 7px 6px;
  border-radius: 8px;
  cursor: pointer;
}

.seg button.on {
  background: var(--xb-surface);
  color: var(--xb-text);
  font-weight: 650;
  box-shadow: 0 1px 3px rgba(0, 0, 0, 0.08);
}

.auth-label {
  display: flex;
  align-items: baseline;
  gap: 6px;
  margin: 10px 0 6px;
  font-size: 13px;
  font-weight: 600;
}

.auth-hint {
  font-size: 11px;
  font-weight: 400;
  color: var(--xb-text-muted);
}

.auth-input {
  width: 100%;
}

.auth-tip {
  margin: 8px 0 0;
  font-size: 11.5px;
  line-height: 1.55;
  color: var(--xb-text-muted);
}

.auth-submit {
  margin-top: 18px;
  height: 42px;
  font-weight: 650;
}

.device-box {
  margin: 16px 0 12px;
  padding: 14px 16px;
  border: 1px dashed var(--xb-border);
  border-radius: 12px;
  text-align: center;
  background: var(--xb-surface-inset);
}

.device-label {
  display: block;
  font-size: 12px;
  color: var(--xb-text-muted);
}

.device-code {
  display: block;
  margin: 8px 0 10px;
  font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
  font-size: 24px;
  letter-spacing: 3px;
  user-select: all;
  color: var(--xb-text);
}

.device-actions {
  display: flex;
  justify-content: center;
  gap: 8px;
}

.device-status {
  margin: 10px 0 0;
  font-size: 12px;
  color: var(--xb-text-secondary);
}
</style>
