import { createApp } from 'vue'
import { createPinia } from 'pinia'
import App from './App.vue'
import router from './router'
import { useSettingsStore } from '@/stores/settings'
import { useSessionsStore } from '@/stores/sessions'
import { useGithubStore } from '@/stores/github'
import './styles/global.css'
import './styles/workspace.css'

const app = createApp(App)
const pinia = createPinia()

app.use(pinia)
app.use(router)

try {
  if (localStorage.getItem('xb-theme') === 'dark') {
    document.documentElement.classList.add('dark')
    document.documentElement.style.backgroundColor = '#0a0a0a'
  }
} catch {
  /* ignore */
}

void useSettingsStore(pinia).init()
void useSessionsStore(pinia).init()
window.setTimeout(() => {
  void useGithubStore(pinia).init()
}, 600)

app.mount('#app')
