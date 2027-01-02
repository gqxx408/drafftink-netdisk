import { computed, ref, watch } from "vue";
import { defineStore } from "pinia";
import { api, listenProgress, normalizeError } from "../api";
import { formatSize } from "../utils";
import type {
  EventPage,
  FileVersion,
  NodeView,
  PendingOp,
  ProgressEvent,
  QuotaView,
  ShareView,
  UploadTask,
} from "../types";

export type PageKey = "files" | "recent" | "shared" | "activity" | "trash" | "preview";
export type ToastTone = "" | "ok" | "warn" | "err";

interface Toast {
  id: number;
  title: string;
  desc: string;
  tone: ToastTone;
}

let toastSeq = 0;

export const useDriveStore = defineStore("drive", () => {
  const configured = ref(false);
  const nodes = ref<NodeView[]>([]);
  const searchResults = ref<NodeView[] | null>(null);
  const uploads = ref<UploadTask[]>([]);
  const localFiles = ref<string[]>([]);
  const versions = ref<FileVersion[]>([]);
  const pending = ref<PendingOp[]>([]);
  const events = ref<EventPage>({ events: [], nextCursor: null });
  const quota = ref<QuotaView | null>(null);
  const shares = ref<ShareView[]>([]);
  const lastError = ref("");
  const search = ref("");
  const viewMode = ref<"list" | "grid">("list");
  const detailVisible = ref(true);
  const uploadFlyoutOpen = ref(false);
  const settingsOpen = ref(false);
  const shareTarget = ref<{ fileId: string; name: string } | null>(null);
  const selectedIds = ref<string[]>([]);
  const selectedNodeId = ref("");
  const progress = ref<Record<string, ProgressEvent>>({});
  const toasts = ref<Toast[]>([]);
  let unlisten: (() => void) | null = null;

  const activeNodes = computed(() => nodes.value.filter((node) => node.deletedAt === null));
  const deletedNodes = computed(() => nodes.value.filter((node) => node.deletedAt !== null));
  const filteredNodes = computed(() => {
    const q = search.value.trim().toLowerCase();
    if (!q) return activeNodes.value;
    return activeNodes.value.filter((node) => node.name.toLowerCase().includes(q));
  });
  const selectedNodes = computed(() => nodes.value.filter((node) => selectedIds.value.includes(node.id)));
  const selectedNode = computed(
    () => nodes.value.find((node) => node.id === selectedNodeId.value) ?? selectedNodes.value[0] ?? null,
  );
  const activeUploadCount = computed(
    () => uploads.value.filter((task) => ["uploading", "hashing", "completing"].includes(task.status)).length,
  );

  function pushToast(title: string, desc = "", tone: ToastTone = ""): void {
    const id = ++toastSeq;
    toasts.value = [...toasts.value, { id, title, desc, tone }];
    window.setTimeout(() => dismissToast(id), 4200);
  }

  function dismissToast(id: number): void {
    toasts.value = toasts.value.filter((toast) => toast.id !== id);
  }

  function notifyError(err: unknown): void {
    const normalized = normalizeError(err);
    lastError.value = `${normalized.code}：${normalized.message}`;
    pushToast(normalized.code, normalized.message, "err");
  }

  function fail(err: unknown): never {
    notifyError(err);
    throw err;
  }

  async function setupListener(): Promise<void> {
    if (unlisten) return;
    unlisten = await listenProgress((event) => {
      progress.value = { ...progress.value, [event.taskId]: event };
    });
  }

  async function configure(baseUrl: string, token: string): Promise<boolean> {
    try {
      await setupListener();
      await api.configure(baseUrl, token);
      configured.value = true;
      lastError.value = "";
      settingsOpen.value = false;
      await Promise.all([
        refresh(),
        refreshUploads(),
        refreshLocalFiles(),
        loadEvents(),
        loadPending(),
        refreshQuota(),
      ]);
      pushToast("已连接校内服务", "token 只保存在 Rust 层", "ok");
      return true;
    } catch (err) {
      notifyError(err);
      return false;
    }
  }

  async function refresh(parentId: string | null = null): Promise<void> {
    try {
      nodes.value = await api.listNodes(parentId, true);
    } catch (err) {
      notifyError(err);
    }
  }

  /** 全库搜索：回车触发；结果非空时文件页切换为搜索结果视图。 */
  async function runGlobalSearch(): Promise<void> {
    const query = search.value.trim();
    if (!query) {
      searchResults.value = null;
      return;
    }
    try {
      searchResults.value = await api.searchNodes(query, 50);
    } catch (err) {
      notifyError(err);
    }
  }

  function clearSearch(): void {
    search.value = "";
    searchResults.value = null;
  }

  watch(search, (value) => {
    if (!value.trim()) searchResults.value = null;
  });

  async function refreshCached(parentId: string | null = null): Promise<void> {
    try {
      nodes.value = await api.cachedNodes(parentId, true);
    } catch (err) {
      notifyError(err);
    }
  }

  async function refreshUploads(): Promise<void> {
    try {
      uploads.value = await api.uploads();
    } catch (err) {
      notifyError(err);
    }
  }

  async function refreshLocalFiles(): Promise<void> {
    try {
      localFiles.value = await api.listLocalFiles();
    } catch (err) {
      notifyError(err);
    }
  }

  async function refreshQuota(): Promise<void> {
    try {
      quota.value = await api.quota();
    } catch (err) {
      notifyError(err);
    }
  }

  async function pickUploadFiles(): Promise<string[]> {
    try {
      const names = await api.pickUploadFiles();
      await refreshLocalFiles();
      return names;
    } catch (err) {
      if (normalizeError(err).code === "E_DRIVE_CANCELLED") return [];
      notifyError(err);
      return [];
    }
  }

  async function pickAndUpload(): Promise<void> {
    const names = await pickUploadFiles();
    if (names.length === 0) return;
    for (const name of names) {
      await uploadFile(name, null, "l1", null);
    }
    uploadFlyoutOpen.value = true;
    pushToast("已加入上传队列", `${names.length} 个文件 · 可在状态栏查看`, "ok");
  }

  async function uploadFile(
    relativePath: string,
    parentId: string | null,
    sensitivity: string,
    versionOf: string | null,
  ): Promise<void> {
    try {
      await api.upload(relativePath, parentId, sensitivity, versionOf);
      await Promise.all([refresh(), refreshUploads(), refreshQuota()]);
    } catch (err) {
      await refreshQuota();
      notifyError(err);
    }
  }

  async function resume(localId: string): Promise<void> {
    try {
      await api.resumeUpload(localId);
      await Promise.all([refresh(), refreshUploads(), refreshQuota()]);
    } catch (err) {
      await refreshQuota();
      notifyError(err);
    }
  }

  async function cancel(localId: string): Promise<void> {
    try {
      await api.cancelUpload(localId);
      await Promise.all([refreshUploads(), refreshQuota()]);
      pushToast("上传已取消", "服务端未完成状态已清理", "warn");
    } catch (err) {
      notifyError(err);
    }
  }

  async function downloadWithDialog(
    fileId: string,
    suggestedName: string,
    version: number | null,
    reviewerToken: string | null,
  ): Promise<void> {
    try {
      const target = await api.saveDownloadTarget(suggestedName);
      await downloadFile(fileId, target, version, reviewerToken);
      pushToast("下载完成", suggestedName, "ok");
    } catch (err) {
      if (normalizeError(err).code !== "E_DRIVE_CANCELLED") notifyError(err);
    }
  }

  async function downloadFile(
    fileId: string,
    relativeTarget: string,
    version: number | null,
    reviewerToken: string | null,
  ): Promise<void> {
    try {
      await api.download(fileId, relativeTarget, version, reviewerToken);
      lastError.value = "";
    } catch (err) {
      notifyError(err);
    }
  }

  async function downloadAndOpen(
    fileId: string,
    suggestedName: string,
    version: number | null,
    reviewerToken: string | null,
  ): Promise<void> {
    try {
      await api.downloadAndOpen(fileId, suggestedName, version, reviewerToken);
      lastError.value = "";
      pushToast("已打开文件", suggestedName, "ok");
    } catch (err) {
      notifyError(err);
    }
  }

  async function loadVersions(fileId: string): Promise<void> {
    try {
      versions.value = await api.listVersions(fileId);
    } catch (err) {
      notifyError(err);
    }
  }

  async function activate(fileId: string, version: number): Promise<void> {
    try {
      await api.activateVersion(fileId, version);
      await refresh();
      pushToast("版本已激活", `v${version}`, "ok");
    } catch (err) {
      notifyError(err);
    }
  }

  async function loadEvents(): Promise<void> {
    try {
      events.value = await api.events(null, 50);
    } catch (err) {
      notifyError(err);
    }
  }

  async function queueDelete(nodeId: string): Promise<void> {
    try {
      await api.queueDelete(nodeId);
      await loadPending();
      pushToast("已移到回收站", "联网后自动重放", "warn");
      selectedIds.value = selectedIds.value.filter((id) => id !== nodeId);
    } catch (err) {
      notifyError(err);
    }
  }

  async function queueRestore(nodeId: string): Promise<void> {
    try {
      await api.queueRestore(nodeId);
      await loadPending();
      pushToast("已加入恢复队列", "联网后自动重放", "ok");
    } catch (err) {
      notifyError(err);
    }
  }

  async function purgeNode(nodeId: string, name: string): Promise<void> {
    if (
      !window.confirm(
        `永久删除「${name}」？对象字节与全部版本将不可恢复。`,
      )
    ) {
      return;
    }
    try {
      const stats = await api.purgeNode(nodeId);
      await Promise.all([refresh(), refreshQuota()]);
      pushToast(
        "已永久删除",
        `${stats.deletedObjects} 个对象 · 释放 ${formatSize(stats.freedBytes)}`,
        "ok",
      );
    } catch (err) {
      notifyError(err);
    }
  }

  async function queueRename(nodeId: string, name: string): Promise<void> {
    try {
      await api.queueRename(nodeId, name);
      await loadPending();
    } catch (err) {
      notifyError(err);
    }
  }

  async function renameNode(nodeId: string, name: string): Promise<void> {
    try {
      await api.renameNode(nodeId, name);
      await refresh();
      pushToast("重命名完成", name, "ok");
    } catch (err) {
      notifyError(err);
    }
  }

  async function loadPending(): Promise<void> {
    try {
      pending.value = await api.pendingOps();
    } catch (err) {
      notifyError(err);
    }
  }

  async function replay(): Promise<number> {
    try {
      const count = await api.replayPending();
      await Promise.all([loadPending(), refresh()]);
      pushToast("离线操作已重放", `${count} 条`, "ok");
      return count;
    } catch (err) {
      notifyError(err);
      return 0;
    }
  }

  async function createShare(fileId: string, name: string, permission: string, ttl: number): Promise<ShareView | null> {
    try {
      const share = await api.createShare(fileId, permission, ttl);
      shares.value = [share, ...shares.value.filter((item) => item.jti !== share.jti)];
      pushToast("卡券已签发", `${name} · jti ${share.jti.slice(0, 8)}…`, "ok");
      return share;
    } catch (err) {
      notifyError(err);
      return null;
    }
  }

  async function revokeShare(jti: string): Promise<void> {
    try {
      await api.revokeShare(jti);
      shares.value = shares.value.filter((share) => share.jti !== jti);
      pushToast("卡券已撤销", `jti ${jti.slice(0, 8)}…`, "warn");
    } catch (err) {
      notifyError(err);
    }
  }

  function openShare(fileId: string, name: string): void {
    shareTarget.value = { fileId, name };
  }

  function closeShare(): void {
    shareTarget.value = null;
  }

  function toggleSelect(id: string, additive = false): void {
    if (additive) {
      selectedIds.value = selectedIds.value.includes(id)
        ? selectedIds.value.filter((item) => item !== id)
        : [...selectedIds.value, id];
    } else {
      selectedIds.value = [id];
    }
    selectedNodeId.value = id;
    const node = nodes.value.find((item) => item.id === id);
    if (node?.file) void loadVersions(node.file.fileId);
  }

  function selectAll(): void {
    selectedIds.value = filteredNodes.value.map((node) => node.id);
  }

  function clearSelection(): void {
    selectedIds.value = [];
  }

  return {
    configured,
    nodes,
    searchResults,
    activeNodes,
    deletedNodes,
    filteredNodes,
    uploads,
    localFiles,
    versions,
    pending,
    events,
    quota,
    shares,
    lastError,
    search,
    viewMode,
    detailVisible,
    uploadFlyoutOpen,
    settingsOpen,
    shareTarget,
    selectedIds,
    selectedNode,
    selectedNodes,
    selectedNodeId,
    activeUploadCount,
    progress,
    toasts,
    pushToast,
    dismissToast,
    configure,
    refresh,
    runGlobalSearch,
    clearSearch,
    refreshCached,
    refreshUploads,
    refreshLocalFiles,
    refreshQuota,
    pickUploadFiles,
    pickAndUpload,
    downloadWithDialog,
    uploadFile,
    resume,
    cancel,
    downloadFile,
    downloadAndOpen,
    queueDelete,
    queueRestore,
    purgeNode,
    queueRename,
    renameNode,
    loadVersions,
    activate,
    loadEvents,
    loadPending,
    replay,
    createShare,
    revokeShare,
    openShare,
    closeShare,
    toggleSelect,
    selectAll,
    clearSelection,
  };
});
