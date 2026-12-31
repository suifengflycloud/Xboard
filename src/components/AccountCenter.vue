<script setup lang="ts">
import { onUnmounted, ref, watch } from 'vue'
import { CloudOutline, CloseOutline, LogOutOutline, SyncOutline } from '@vicons/ionicons5'
import { NButton, NIcon, NInput, NModal, useMessage } from 'naive-ui'
import { useGithubStore } from '@/stores/github'

const props = defineProps<{ show: boolean }>()
const emit = defineEmits<{ 'update:show': [boolean]; logout: [] }>()

const gh = useGithubStore()
const message = useMessage()

const repo = ref('')
const branch = ref('main')
const path = ref('xboard')
const passphrase = ref('')
const saving = ref(false)

function syncForm() {
  repo.value = gh.config.repo || ''
  branch.value = gh.config.branch || 'main'
  path.value = gh.config.path || 'xboard'
  passphrase.value = ''
}

watch(
  () => props.show,
  (show) => {
    if (show) {
      syncForm()
      void gh.refreshConfig()
      void gh.refreshAccount()
    }
  },
)

async function saveConfig() {
  saving.value = true
  try {
    const cfg = await gh.saveConfig(repo.value, branch.value, path.value)
    repo.value = cfg.repo
    branch.value = cfg.branch
    path.value = cfg.path
    message.success('同步配置已保存')
  } catch (e) {
    message.error(e instanceof Error ? e.message : String(e))
  } finally {
    saving.value = false
  }
}

async function runSync() {
  if (!gh.account) {
    message.warning('请先登录 GitHub 账号')
    return
  }
  if (passphrase.value.trim() && passphrase.value.trim().length < 12) {
    message.warning('同步口令至少 12 位')
    return
  }
  try {
    const cfg = await gh.saveConfig(repo.value, branch.value, path.value)
    repo.value = cfg.repo
    branch.value = cfg.branch
    path.value = cfg.path
    const summary = await gh.runSync(passphrase.value.trim() || undefined)
    passphrase.value = ''
    message.success(`同步完成：${summary.message}`)
  } catch (e) {
    message.error(e instanceof Error ? e.message : String(e))
  }
}

async function logout() {
  emit('logout')
}

onUnmounted(() => {
  passphrase.value = ''
})
</script>

<template>
  <NModal
    :show="props.show"
    :auto-focus="false"
    :trap-focus="false"
    :z-index="4400"
    @update:show="emit('update:show', $event)"
  >
    <div class="center-win">
      <header class="center-hero">
        <span class="avatar lg">
          <img v-if="gh.account?.avatar_url" :src="gh.account.avatar_url" alt="" class="avatar-img" />
          <template v-else>{{ (gh.account?.login || '?').slice(0, 1).toUpperCase() }}</template>
        </span>
        <div class="hero-meta">
          <strong>{{ gh.account?.name || gh.account?.login || '未登录' }}</strong>
          <span>{{ gh.account ? `GitHub · ${gh.account.login}` : '尚未登录 GitHub' }}</span>
        </div>
        <button type="button" class="hero-out" title="关闭" @click="emit('update:show', false)">
          <NIcon :size="18"><CloseOutline /></NIcon>
        </button>
      </header>

      <div class="pane">
        <h4 class="sec-title">
          <NIcon :size="16"><CloudOutline /></NIcon>
          GitHub 账号
        </h4>
        <p v-if="gh.account" class="lead">
          已登录 GitHub 账号 <strong>{{ gh.account.login }}</strong>，用于访问你的私有同步仓库。
        </p>
        <p v-else class="lead">尚未登录 GitHub。所有本地功能不登录也能正常使用。</p>
        <NButton v-if="gh.account" size="small" secondary @click="logout">
          <template #icon><NIcon><LogOutOutline /></NIcon></template>
          退出 GitHub 登录
        </NButton>

        <h4 class="sec-title" style="margin-top: 22px">
          <NIcon :size="16"><SyncOutline /></NIcon>
          跨设备同步（GitHub 私有仓库）
        </h4>
        <p class="lead">
          同步内容：<strong>连接配置</strong>（逐条加密）、<strong>云笔记</strong>（加密）、<strong>图床图片</strong>（加密），
          全部以 AES-256-GCM 端到端加密后上传到你的私有仓库。
          <strong>AI 配置与 API Key 只保存在本机，不会参与同步。</strong>
        </p>

        <div class="form-grid">
          <label class="field">
            <span>仓库（owner/repo）</span>
            <NInput v-model:value="repo" size="small" placeholder="例如 myname/xboard-sync" />
          </label>
          <div class="row2">
            <label class="field">
              <span>分支</span>
              <NInput v-model:value="branch" size="small" placeholder="main" />
            </label>
            <label class="field">
              <span>仓库内路径</span>
              <NInput v-model:value="path" size="small" placeholder="xboard" />
            </label>
          </div>
          <label class="field">
            <span>同步口令（至少 12 位；已设置过可留空）</span>
            <NInput
              v-model:value="passphrase"
              size="small"
              type="password"
              show-password-on="click"
              :placeholder="gh.config.has_passphrase ? '已设置，留空则继续使用本机保存的密钥' : '首次同步必须设置，其他设备需输入相同口令'"
            />
          </label>
        </div>

        <div class="actions">
          <NButton size="small" :loading="saving" @click="saveConfig">保存配置</NButton>
          <NButton size="small" type="primary" :loading="gh.syncing" :disabled="!gh.account" @click="runSync">
            立即同步
          </NButton>
        </div>

        <p class="status-line">
          上次同步：{{ gh.config.last_sync || '尚未同步' }}
          <template v-if="gh.config.has_passphrase"> · 本机已保存同步密钥</template>
        </p>
        <p v-if="gh.lastResult" class="ok-line">{{ gh.lastResult.message }}</p>
        <p class="foot-tip">
          仓库需为<strong>私有仓库</strong>；Token 仅需该仓库 Contents 读写权限。同步文件在仓库中的位置：
          <code>{{ (path || 'xboard').replace(/^\/+|\/+$/g, '') }}/profiles/profiles.json</code>、
          <code>{{ (path || 'xboard').replace(/^\/+|\/+$/g, '') }}/notes/notes.json</code>、
          <code>{{ (path || 'xboard').replace(/^\/+|\/+$/g, '') }}/images/*.enc</code>。
        </p>
      </div>
    </div>
  </NModal>
</template>

<style scoped>
.center-win {
  width: min(620px, 92vw);
  max-height: 90vh;
  overflow-y: auto;
  border-radius: 16px;
  background: var(--xb-surface, #fff);
  color: var(--xb-text, #111);
  box-shadow: var(--xb-shadow-lg);
}

.center-hero {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 18px 20px;
  border-bottom: 1px solid var(--xb-border);
}

.avatar.lg {
  width: 48px;
  height: 48px;
  border-radius: 50%;
  display: flex;
  align-items: center;
  justify-content: center;
  background: var(--xb-primary);
  color: var(--xb-on-primary);
  font-size: 18px;
  font-weight: 700;
  overflow: hidden;
  flex-shrink: 0;
}

.avatar-img {
  width: 100%;
  height: 100%;
  object-fit: cover;
  display: block;
}

.hero-meta {
  min-width: 0;
  flex: 1;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.hero-meta strong {
  font-size: 16px;
}

.hero-meta span {
  font-size: 12px;
  color: var(--xb-text-muted);
}

.hero-out {
  border: 0;
  background: transparent;
  color: var(--xb-text-muted);
  cursor: pointer;
  padding: 6px;
  border-radius: 8px;
}

.hero-out:hover {
  background: var(--xb-surface-inset);
}

.pane {
  padding: 18px 20px 20px;
}

.sec-title {
  display: flex;
  align-items: center;
  gap: 6px;
  margin: 0 0 8px;
  font-size: 14px;
}

.lead {
  margin: 0 0 12px;
  font-size: 12.5px;
  line-height: 1.65;
  color: var(--xb-text-secondary);
}

.form-grid {
  display: grid;
  gap: 10px;
  margin-top: 12px;
}

.row2 {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 10px;
}

.field {
  display: flex;
  flex-direction: column;
  gap: 5px;
  font-size: 12px;
  color: var(--xb-text-secondary);
}

.actions {
  display: flex;
  gap: 8px;
  margin-top: 14px;
}

.status-line {
  margin: 12px 0 0;
  font-size: 12px;
  color: var(--xb-text-muted);
}

.ok-line {
  margin: 6px 0 0;
  font-size: 12px;
  color: #16a34a;
}

.foot-tip {
  margin: 12px 0 0;
  font-size: 11.5px;
  line-height: 1.6;
  color: var(--xb-text-muted);
}

.foot-tip code {
  font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
  font-size: 11px;
  padding: 1px 4px;
  border-radius: 4px;
  background: var(--xb-surface-inset);
}

@media (max-width: 560px) {
  .row2 {
    grid-template-columns: 1fr;
  }
}
</style>
