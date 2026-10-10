/**
 * 路由配置
 * 作者: TanXiang
 *
 * 五个主视图与计划书第五章 views/ 目录一一对应
 */
import { createRouter, createWebHashHistory } from "vue-router";

const router = createRouter({
  // 使用 hash history，兼容 Tauri webview
  history: createWebHashHistory(),
  routes: [
    {
      path: "/",
      name: "dashboard",
      component: () => import("@/views/DashboardView/index.vue"),
      meta: { title: `Auroweave v${__APP_VERSION__}` },
    },
    {
      path: "/stats",
      name: "stats",
      component: () => import("@/views/StatsView/index.vue"),
      meta: { title: "流量统计" },
    },
    {
      path: "/proxies",
      name: "proxies",
      component: () => import("@/views/ProxiesView/index.vue"),
      meta: { title: "代理节点" },
    },
    {
      path: "/subscriptions",
      name: "subscriptions",
      component: () => import("@/views/SubscriptionsView/index.vue"),
      meta: { title: "订阅管理" },
    },
    {
      path: "/routing",
      name: "routing",
      component: () => import("@/views/RoutingView.vue"),
      meta: { title: "分流配置" },
    },

    {
      path: "/audit",
      name: "audit",
      component: () => import("@/views/AuditView/index.vue"),
      meta: { title: "安全审计" },
    },
    {
      path: "/speedtest",
      name: "speedtest",
      component: () => import("@/views/SpeedtestView/index.vue"),
      meta: { title: "智能测速" },
    },
    {
      path: "/settings",
      name: "settings",
      component: () => import("@/views/SettingsView.vue"),
      meta: { title: "设置" },
    },
    // 未匹配路由重定向到 Dashboard
    {
      path: "/:pathMatch(.*)*",
      redirect: "/",
    },
  ],
});

export default router;
