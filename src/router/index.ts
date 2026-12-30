import { createRouter, createWebHashHistory, createWebHistory, RouteRecordRaw } from 'vue-router'
import MainLayout from '@/layouts/MainLayout.vue'
import HomeView from '@/views/HomeView.vue'

const loadDatabase = () => import('@/views/DatabaseView.vue')
const loadRedis = () => import('@/views/RedisView.vue')
const loadFtp = () => import('@/views/FtpView.vue')
const loadApi = () => import('@/views/ApiView.vue')
const loadSoftware = () => import('@/views/SoftwareView.vue')
const loadTunnel = () => import('@/views/TunnelView.vue')
const loadNotes = () => import('@/views/NotesView.vue')
const loadTools = () => import('@/views/ToolboxView.vue')
const loadSettings = () => import('@/views/SettingsView.vue')

const NAV_LOADERS: Record<string, () => Promise<unknown>> = {
  home: () => Promise.resolve(),
  database: loadDatabase,
  redis: loadRedis,
  ftp: loadFtp,
  api: loadApi,
  software: loadSoftware,
  tunnel: loadTunnel,
  notes: loadNotes,
  tools: loadTools,
  settings: loadSettings,
}

export function prefetchNav(key?: string) {
  if (key) {
    void NAV_LOADERS[key]?.()
    return
  }
  Object.values(NAV_LOADERS).forEach((load) => {
    void load()
  })
}

const routes: RouteRecordRaw[] = [
  {
    path: '/',
    component: MainLayout,
    children: [
      {
        path: '',
        name: 'home',
        component: HomeView,
      },
      {
        path: 'database',
        name: 'database',
        component: loadDatabase,
      },
      {
        path: 'redis',
        name: 'redis',
        component: loadRedis,
      },
      {
        path: 'software',
        name: 'software',
        component: loadSoftware,
      },
      {
        path: 'ftp',
        name: 'ftp',
        component: loadFtp,
      },
      {
        path: 'api',
        name: 'api',
        component: loadApi,
      },
      {
        path: 'tunnel',
        name: 'tunnel',
        component: loadTunnel,
      },
      {
        path: 'notes',
        name: 'notes',
        component: loadNotes,
      },
      {
        path: 'tools',
        name: 'tools',
        component: loadTools,
      },
      {
        path: 'api/history',
        name: 'api-history',
        redirect: { name: 'api', query: { pane: 'capture' } },
      },
      {
        path: 'settings',
        name: 'settings',
        component: loadSettings,
      },
    ],
  },
]

const router = createRouter({
  history: import.meta.env.PROD ? createWebHashHistory() : createWebHistory(),
  routes,
})

// 隐私：桌面端不再向任何远端服务上报页面访问记录或“日活心跳”。保留路由定义本身。
export default router
