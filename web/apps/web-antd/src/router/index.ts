import { shallowRef, watch } from 'vue';
import { createRouter, createWebHistory, type RouteRecordRaw } from 'vue-router';
import { generateRoutesByFrontend } from '@vben/utils';
import {
  Activity,
  Boxes,
  ClipboardList,
  Contact,
  KeyRound,
  LayoutDashboard,
  Monitor,
  Settings2,
  ShieldCheck,
  UsersRound,
} from 'lucide-vue-next';
import { me, restore } from '../desk/api';
import { ApiError } from '../desk/client';
import Login from '../desk/Login.vue';

declare module 'vue-router' {
  interface RouteMeta {
    authority?: string[];
    title?: string;
    group?: string;
    icon?: typeof Activity;
  }
}

const staff = ['super_admin', 'admin', 'auditor'];
const pages: RouteRecordRaw[] = [
  {
    path: '/overview',
    component: () => import('../desk/Overview.vue'),
    meta: { title: '概览', group: '工作台', icon: LayoutDashboard },
  },
  {
    path: '/users',
    component: () => import('../desk/Users.vue'),
    meta: { title: '用户', group: '组织管理', icon: Contact },
  },
  {
    path: '/user-groups',
    component: () => import('../desk/Groups.vue'),
    props: { kind: 'user' },
    meta: { title: '用户组', group: '组织管理', icon: UsersRound },
  },
  {
    path: '/devices',
    component: () => import('../desk/Devices.vue'),
    meta: { title: '设备', group: '设备管理', icon: Monitor },
  },
  {
    path: '/device-groups',
    component: () => import('../desk/Groups.vue'),
    props: { kind: 'device' },
    meta: { title: '设备组', group: '设备管理', icon: Boxes },
  },
  {
    path: '/tokens',
    component: () => import('../desk/Tokens.vue'),
    meta: { title: '入网令牌', group: '设备管理', icon: KeyRound },
  },
  {
    path: '/policies',
    component: () => import('../desk/Policies.vue'),
    meta: { title: '授权策略', group: '访问控制', icon: ShieldCheck },
  },
  {
    path: '/sessions',
    component: () => import('../desk/Records.vue'),
    props: { kind: 'sessions' },
    meta: { title: '会话记录', group: '访问控制', icon: Activity },
  },
  {
    path: '/audit-logs',
    component: () => import('../desk/Records.vue'),
    props: { kind: 'audit' },
    meta: { title: '操作日志', group: '访问控制', icon: ClipboardList },
  },
  {
    path: '/settings',
    component: () => import('../desk/Settings.vue'),
    meta: { title: '系统设置', group: '系统', icon: Settings2, authority: ['super_admin'] },
  },
];
for (const page of pages) page.meta!.authority ??= staff;

export const menu = shallowRef<RouteRecordRaw[]>([]);
export const loginError = shallowRef('');
export const router = createRouter({
  history: createWebHistory(),
  routes: [
    { path: '/login', component: Login, meta: { title: '登录' } },
    ...pages,
    { path: '/:pathMatch(.*)*', redirect: '/overview' },
  ],
  scrollBehavior: () => ({ top: 0 }),
});

let initial = true;
router.beforeEach(async (to) => {
  if (initial) {
    initial = false;
    if (to.path !== '/login') {
      try {
        await restore();
      } catch (error) {
        if (!(error instanceof ApiError && error.status === 401)) {
          loginError.value = (error as Error).message;
        }
      }
    }
  }
  if (!me.value) {
    return to.path === '/login' || { path: '/login', query: { redirect: to.fullPath }, replace: true };
  }
  menu.value = await generateRoutesByFrontend(pages, [me.value.role]);
  return menu.value.some((page) => page.path === to.path) || '/overview';
});

export function loginDestination(path: unknown) {
  // 仅接受本地已注册的页面，跳转时再次检查当前角色。
  if (typeof path === 'string' && pages.some((p) => p.path === path.split(/[?#]/)[0])) return path;
  return '/overview';
}

watch(me, (user, old) => {
  if (!user && old) {
    menu.value = [];
    void router.replace('/login');
  }
});
router.afterEach((to) => {
  document.title = (to.meta.title || '管理后台') + ' · Desk';
});
