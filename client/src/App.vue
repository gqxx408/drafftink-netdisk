<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, provide, ref, type Component } from "vue";
import { useDriveStore, type PageKey } from "./stores/drive";
import { ICONS } from "./icons";
import { openContextMenuKey } from "./injection";
import { formatSize } from "./utils";
import type { NodeView } from "./types";
import AppIcon from "./components/AppIcon.vue";
import FileExplorer from "./components/FileExplorer.vue";
import RecentView from "./components/RecentView.vue";
import SharedView from "./components/SharedView.vue";
import ActivityView from "./components/ActivityView.vue";
import TrashView from "./components/TrashView.vue";
import PreviewView from "./components/PreviewView.vue";
import ShareModal from "./components/ShareModal.vue";
import SettingsModal from "./components/SettingsModal.vue";
import UploadFlyout from "./components/UploadFlyout.vue";

const store = useDriveStore();
const page = ref<PageKey>("files");
const ctx = ref<{ show: boolean; x: number; y: number; node: NodeView | null }>({
  show: false,
  x: 0,
  y: 0,
  node: null,
});

const pages: Record<PageKey, Component> = {
  files: FileExplorer,
  recent: RecentView,
  shared: SharedView,
  activity: ActivityView,
  trash: TrashView,
  preview: PreviewView,
};
const currentPage = computed(() => pages[page.value]);
const pageTitle = computed(
  () =>
    ({
      files: "我的文件",
      recent: "最近",
      shared: "共享",
      activity: "传输与活动",
      trash: "回收站",
      preview: "预览 / 详情",
    })[page.value],
);

const navItems: { key: PageKey; label: string; icon: string }[] = [
  { key: "files", label: "我的文件", icon: "home" },
  { key: "recent", label: "最近", icon: "clock" },
  { key: "shared", label: "共享", icon: "share" },
  { key: "activity", label: "传输与活动", icon: "activity" },
  { key: "trash", label: "回收站", icon: "trash" },
  { key: "preview", label: "预览 / 详情", icon: "eye" },
];

function badgeFor(key: PageKey): number {
  if (key === "shared") return store.shares.length;
  if (key === "activity") return store.pending.length;
  if (key === "trash") return store.deletedNodes.length;
  return 0;
}

const queuePercent = computed(() => {
  const active = store.uploads.filter((task) =>
    ["uploading", "hashing", "completing"].includes(task.status),
  );
  if (active.length === 0) return 0;
  const total = active.reduce((sum, task) => sum + task.sizeBytes, 0);
  const done = active.reduce((sum, task) => {
    const event = store.progress[task.localId];
    return sum + (event?.uploadedBytes ?? 0);
  }, 0);
  return total > 0 ? Math.min(100, Math.round((done / total) * 100)) : 0;
});

const quotaPercent = computed(() => {
  const q = store.quota;
  if (!q || q.quotaBytes <= 0) return 0;
  return Math.min(100, Math.round(((q.usedBytes + q.reservedBytes) / q.quotaBytes) * 100));
});
const quotaHead = computed(() => {
  const q = store.quota;
  return q ? `${formatSize(q.usedBytes + q.reservedBytes)} / ${formatSize(q.quotaBytes)}` : "—";
});
const quotaFoot = computed(() => {
  const q = store.quota;
  if (!q) return "连接后显示真实配额 · 校内服务器";
  const base = `可用 ${formatSize(q.availableBytes)} · ${q.fileCount} 个文件`;
  return q.reservedBytes > 0 ? `在途 ${formatSize(q.reservedBytes)} · ${base}` : base;
});

function openContextMenu(x: number, y: number, node: NodeView): void {
  ctx.value = {
    show: true,
    x: Math.min(x, window.innerWidth - 230),
    y: Math.min(y, window.innerHeight - 390),
    node,
  };
}

function closeContextMenu(): void {
  ctx.value.show = false;
}

provide(openContextMenuKey, openContextMenu);

async function menuAction(action: string): Promise<void> {
  const node = ctx.value.node;
  closeContextMenu();
  if (!node) return;
  const fileId = node.file?.fileId;
  if (action === "下载" && fileId) {
    await store.downloadWithDialog(fileId, node.name, null, null);
  } else if (action === "预览 / 详情") {
    store.selectedNodeId = node.id;
    page.value = "preview";
  } else if (action === "分享（能力卡券）" && fileId) {
    store.openShare(fileId, node.name);
  } else if (action === "重命名") {
    const name = window.prompt("重命名", node.name);
    if (name && name.trim()) await store.renameNode(node.id, name.trim());
  } else if (action === "移到回收站") {
    await store.queueDelete(node.id);
  } else {
    store.pushToast("深链待接入", `${action} · drafftink:// 协议`, "warn");
  }
}

function onKeydown(event: KeyboardEvent): void {
  if (event.key === "Escape") {
    closeContextMenu();
    store.shareTarget = null;
    store.settingsOpen = false;
    store.uploadFlyoutOpen = false;
  }
}

onMounted(() => {
  document.addEventListener("click", closeContextMenu);
  document.addEventListener("keydown", onKeydown);
});
onBeforeUnmount(() => {
  document.removeEventListener("click", closeContextMenu);
  document.removeEventListener("keydown", onKeydown);
});
</script>

<template>
  <svg class="sprite" aria-hidden="true">
    <defs>
      <symbol v-for="(paths, name) in ICONS" :id="`i-${name}`" :key="name" viewBox="0 0 24 24" v-html="paths" />
    </defs>
  </svg>

  <header class="app-header">
    <div class="brand">
      <div class="brand-mark"><AppIcon name="cloud" /></div>
      <div>
        <div class="brand-name">drafftink <span>网盘</span></div>
        <div class="brand-sub">校本教学 · 文件基座</div>
      </div>
    </div>
    <div class="global-search">
      <AppIcon name="search" />
      <input
        v-model="store.search"
        placeholder="搜索全库文件，回车执行…"
        autocomplete="off"
        @keyup.enter="store.runGlobalSearch()"
      />
    </div>
    <div class="header-actions">
      <button class="icon-btn" title="上传" @click="store.pickAndUpload()"><AppIcon name="upload" size="lg" /></button>
      <button class="icon-btn" title="通知" @click="store.pushToast('离线队列', `${store.pending.length} 条待重放`, 'ok')">
        <AppIcon name="bell" size="lg" /><span class="dot"></span>
      </button>
      <button class="icon-btn" title="设置" @click="store.settingsOpen = true">
        <AppIcon name="settings" size="lg" />
      </button>
      <div class="avatar" title="校本账号">郭</div>
    </div>
  </header>

  <div class="app-body">
    <aside class="sidebar">
      <div class="nav-label">文件</div>
      <button
        v-for="item in navItems.slice(0, 5)"
        :key="item.key"
        class="nav-item"
        :class="{ active: page === item.key }"
        @click="page = item.key"
      >
        <AppIcon :name="item.icon" /><span>{{ item.label }}</span>
        <span v-if="badgeFor(item.key)" class="count">{{ badgeFor(item.key) }}</span>
      </button>
      <div class="nav-label">校本集成</div>
      <button
        v-for="item in navItems.slice(5)"
        :key="item.key"
        class="nav-item"
        :class="{ active: page === item.key }"
        @click="page = item.key"
      >
        <AppIcon :name="item.icon" /><span>{{ item.label }}</span>
      </button>
      <button class="nav-item" @click="store.shareTarget = { fileId: store.selectedNode?.file?.fileId ?? '', name: store.selectedNode?.name ?? '未选择文件' }">
        <AppIcon name="key" /><span>签发卡券</span>
      </button>
      <div class="sidebar-spacer"></div>
      <div class="quota">
        <div class="quota-head"><span>存储用量</span><span>{{ quotaHead }}</span></div>
        <div class="quota-bar"><i :style="{ width: `${quotaPercent}%` }"></i></div>
        <div class="quota-foot">{{ quotaFoot }}</div>
      </div>
      <div class="edge-note">camera · drn 走本地深链交接，不链接中心契约</div>
    </aside>

    <main class="workspace">
      <component :is="currentPage" @open-page="(key: PageKey) => (page = key)" />
    </main>
  </div>

  <footer class="statusbar">
    <span class="sb-item click" @click="store.uploadFlyoutOpen = !store.uploadFlyoutOpen">
      <AppIcon :name="store.activeUploadCount ? 'sync' : 'check'" />
      <span>{{ store.activeUploadCount ? `${store.activeUploadCount} 个文件上传中` : "传输队列空闲" }}</span>
      <span class="sb-progress"><i :style="{ width: `${queuePercent}%` }"></i></span>
    </span>
    <span class="sb-item"><AppIcon name="shield" /> RS256 / JWKS · 卡券已验签</span>
    <div class="sb-right">
      <span>{{ store.configured ? `当前视图：${pageTitle}` : "未连接" }}</span>
      <span>
        <span class="pulse" :style="{ display: store.configured ? 'inline-block' : 'none' }"></span>
        {{ store.configured ? "已连接校内服务" : "请先配置连接" }}
      </span>
    </div>
  </footer>

  <div class="context-menu" :class="{ show: ctx.show }" :style="{ left: `${ctx.x}px`, top: `${ctx.y}px` }" @click.stop>
    <button v-for="action in ['下载', '预览 / 详情', '分享（能力卡券）', '重命名']" :key="action" @click="menuAction(action)">
      <AppIcon :name="action.includes('下载') ? 'download' : action.includes('预览') ? 'eye' : action.includes('分享') ? 'key' : 'edit'" />
      {{ action }}
    </button>
    <div class="divider"></div>
    <button v-for="action in ['发送到作业', '插入到白板', '作为试卷讲评']" :key="action" @click="menuAction(action)">
      <AppIcon :name="action.includes('作业') ? 'send' : action.includes('白板') ? 'board' : 'slides'" />
      {{ action }}
      <span class="tail" style="margin-left: auto; font-size: 10px; color: var(--text-faint)">深链</span>
    </button>
    <div class="divider"></div>
    <button class="danger" @click="menuAction('移到回收站')"><AppIcon name="trash" /> 移到回收站</button>
    <div class="hint">深链 · drafftink:// 协议</div>
  </div>

  <ShareModal />
  <SettingsModal />
  <UploadFlyout />

  <div class="toast-stack">
    <div v-for="toast in store.toasts" :key="toast.id" class="toast" :class="toast.tone">
      <div style="flex: 1">
        <div class="t">{{ toast.title }}</div>
        <div v-if="toast.desc" class="d">{{ toast.desc }}</div>
      </div>
      <button class="close icon-btn" style="width: 22px; height: 22px" @click="store.dismissToast(toast.id)">
        <AppIcon name="close" />
      </button>
    </div>
  </div>
</template>

<style scoped>
.sprite { position: absolute; width: 0; height: 0; overflow: hidden; }
.nav-item { border: 0; width: 100%; text-align: left; background: transparent; }
</style>
