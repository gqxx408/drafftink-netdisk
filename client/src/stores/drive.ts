import { computed, ref } from "vue";
import { defineStore } from "pinia";
import { api, listenProgress, normalizeError } from "../api";
import type { EventPage, FileVersion, NodeView, PendingOp, ProgressEvent, UploadTask } from "../types";

export const useDriveStore = defineStore("drive", () => {
  const configured = ref(false);
  const nodes = ref<NodeView[]>([]);
  const uploads = ref<UploadTask[]>([]);
  const localFiles = ref<string[]>([]);
  const versions = ref<FileVersion[]>([]);
  const pending = ref<PendingOp[]>([]);
  const events = ref<EventPage>({ events: [], nextCursor: null });
  const lastError = ref("");
  const selectedFileId = ref("");
  const selectedNodeId = ref("");
  const progress = ref<Record<string, ProgressEvent>>({});
  let unlisten: (() => void) | null = null;

  const activeNodes = computed(() => nodes.value.filter((node) => node.deletedAt === null));
  const deletedNodes = computed(() => nodes.value.filter((node) => node.deletedAt !== null));

  function fail(err: unknown): never {
    const normalized = normalizeError(err);
    lastError.value = `${normalized.code}：${normalized.message}`;
    throw err;
  }

  async function setupListener(): Promise<void> {
    if (unlisten) return;
    unlisten = await listenProgress((event) => {
      progress.value = { ...progress.value, [event.taskId]: event };
    });
  }

  async function configure(baseUrl: string, token: string): Promise<void> {
    try {
      await setupListener();
      await api.configure(baseUrl, token);
      configured.value = true;
      lastError.value = "";
      await Promise.all([refresh(), refreshUploads(), refreshLocalFiles()]);
    } catch (err) {
      fail(err);
    }
  }

  async function refresh(parentId: string | null = null): Promise<void> {
    try {
      nodes.value = await api.listNodes(parentId, true);
    } catch (err) {
      fail(err);
    }
  }

  async function refreshCached(parentId: string | null = null): Promise<void> {
    try {
      nodes.value = await api.cachedNodes(parentId, true);
    } catch (err) {
      fail(err);
    }
  }

  async function refreshUploads(): Promise<void> {
    try {
      uploads.value = await api.uploads();
    } catch (err) {
      fail(err);
    }
  }

  async function refreshLocalFiles(): Promise<void> {
    try {
      localFiles.value = await api.listLocalFiles();
    } catch (err) {
      fail(err);
    }
  }

  async function pickUploadFiles(): Promise<string[]> {
    try {
      const names = await api.pickUploadFiles();
      await refreshLocalFiles();
      return names;
    } catch (err) {
      if (normalizeError(err).code === "E_DRIVE_CANCELLED") return [];
      fail(err);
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
    } catch (err) {
      if (normalizeError(err).code === "E_DRIVE_CANCELLED") return;
      fail(err);
    }
  }

  async function uploadFile(
    relativePath: string,
    parentId: string | null,
    sensitivity: string,
    versionOf: string | null,
  ): Promise<void> {
    try {
      await api.upload(relativePath, parentId, sensitivity, versionOf);
      await Promise.all([refresh(), refreshUploads()]);
    } catch (err) {
      fail(err);
    }
  }

  async function resume(localId: string): Promise<void> {
    try {
      await api.resumeUpload(localId);
      await Promise.all([refresh(), refreshUploads()]);
    } catch (err) {
      fail(err);
    }
  }

  async function cancel(localId: string): Promise<void> {
    try {
      await api.cancelUpload(localId);
      await refreshUploads();
    } catch (err) {
      fail(err);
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
      fail(err);
    }
  }

  async function loadVersions(fileId: string): Promise<void> {
    try {
      versions.value = await api.listVersions(fileId);
    } catch (err) {
      fail(err);
    }
  }

  async function activate(fileId: string, version: number): Promise<void> {
    try {
      await api.activateVersion(fileId, version);
      await refresh();
    } catch (err) {
      fail(err);
    }
  }

  async function loadEvents(): Promise<void> {
    try {
      events.value = await api.events(null, 50);
    } catch (err) {
      fail(err);
    }
  }

  async function queueDelete(nodeId: string): Promise<void> {
    try {
      await api.queueDelete(nodeId);
      await loadPending();
    } catch (err) {
      fail(err);
    }
  }

  async function queueRestore(nodeId: string): Promise<void> {
    try {
      await api.queueRestore(nodeId);
      await loadPending();
    } catch (err) {
      fail(err);
    }
  }

  async function queueRename(nodeId: string, name: string): Promise<void> {
    try {
      await api.queueRename(nodeId, name);
      await loadPending();
    } catch (err) {
      fail(err);
    }
  }

  async function loadPending(): Promise<void> {
    try {
      pending.value = await api.pendingOps();
    } catch (err) {
      fail(err);
    }
  }

  async function replay(): Promise<number> {
    try {
      const count = await api.replayPending();
      await Promise.all([loadPending(), refresh()]);
      return count;
    } catch (err) {
      fail(err);
    }
  }

  return {
    configured,
    nodes,
    activeNodes,
    deletedNodes,
    uploads,
    localFiles,
    versions,
    pending,
    events,
    lastError,
    selectedFileId,
    selectedNodeId,
    progress,
    configure,
    refresh,
    refreshCached,
    refreshUploads,
    refreshLocalFiles,
    pickUploadFiles,
    downloadWithDialog,
    uploadFile,
    resume,
    cancel,
    downloadFile,
    queueDelete,
    queueRestore,
    queueRename,
    loadVersions,
    activate,
    loadEvents,
    loadPending,
    replay,
  };
});
