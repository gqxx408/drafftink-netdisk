import { invoke } from "@tauri-apps/api/core";
import type {
  EventPage,
  FileRef,
  FileVersion,
  NodeView,
  PendingOp,
  ProgressEvent,
  PurgeStats,
  QuotaView,
  ShareView,
  UploadTask,
} from "./types";

/** 前端只发 invoke：不读文件字节、不持有 token、不直接访问网络。 */
export const api = {
  configure(baseUrl: string, token: string): Promise<void> {
    return invoke("configure", { baseUrl, token });
  },
  listNodes(parentId: string | null, includeDeleted: boolean): Promise<NodeView[]> {
    return invoke("list_nodes", { parentId, includeDeleted });
  },
  cachedNodes(parentId: string | null, includeDeleted: boolean): Promise<NodeView[]> {
    return invoke("cached_nodes", { parentId, includeDeleted });
  },
  searchNodes(query: string, limit: number): Promise<NodeView[]> {
    return invoke("search_nodes", { query, limit });
  },
  listLocalFiles(): Promise<string[]> {
    return invoke("list_local_files");
  },
  pickUploadFiles(): Promise<string[]> {
    return invoke("pick_upload_files");
  },
  saveDownloadTarget(suggestedName: string): Promise<string> {
    return invoke("save_download_target", { suggestedName });
  },
  upload(
    relativePath: string,
    parentId: string | null,
    sensitivity: string,
    versionOf: string | null,
  ): Promise<FileRef> {
    return invoke("upload", { relativePath, parentId, sensitivity, versionOf });
  },
  resumeUpload(localId: string): Promise<FileRef> {
    return invoke("resume_upload", { localId });
  },
  cancelUpload(localId: string): Promise<void> {
    return invoke("cancel_upload", { localId });
  },
  uploads(): Promise<UploadTask[]> {
    return invoke("uploads");
  },
  download(
    fileId: string,
    relativeTarget: string,
    version: number | null,
    reviewerToken: string | null,
  ): Promise<void> {
    return invoke("download", { fileId, relativeTarget, version, reviewerToken });
  },
  downloadAndOpen(
    fileId: string,
    suggestedName: string,
    version: number | null,
    reviewerToken: string | null,
  ): Promise<string> {
    return invoke("download_and_open", { fileId, suggestedName, version, reviewerToken });
  },
  createShare(fileId: string, permission: string, ttlSeconds: number | null): Promise<ShareView> {
    return invoke("create_share", { fileId, permission, ttlSeconds });
  },
  revokeShare(jti: string): Promise<void> {
    return invoke("revoke_share", { jti });
  },
  listVersions(fileId: string): Promise<FileVersion[]> {
    return invoke("list_versions", { fileId });
  },
  activateVersion(fileId: string, version: number): Promise<FileRef> {
    return invoke("activate_version", { fileId, version });
  },
  events(since: string | null, limit: number): Promise<EventPage> {
    return invoke("events", { since, limit });
  },
  quota(): Promise<QuotaView> {
    return invoke("quota");
  },
  purgeNode(nodeId: string): Promise<PurgeStats> {
    return invoke("purge_node", { nodeId });
  },
  queueRename(nodeId: string, name: string): Promise<void> {
    return invoke("queue_rename", { nodeId, name });
  },
  queueDelete(nodeId: string): Promise<void> {
    return invoke("queue_delete", { nodeId });
  },
  queueRestore(nodeId: string): Promise<void> {
    return invoke("queue_restore", { nodeId });
  },
  pendingOps(): Promise<PendingOp[]> {
    return invoke("pending_ops");
  },
  replayPending(): Promise<number> {
    return invoke("replay_pending");
  },
  renameNode(nodeId: string, name: string): Promise<NodeView> {
    return invoke("rename_node", { nodeId, name });
  },
};

export async function listenProgress(handler: (event: ProgressEvent) => void): Promise<() => void> {
  const { listen } = await import("@tauri-apps/api/event");
  return listen<ProgressEvent>("drive://progress", (event) => handler(event.payload));
}

export function normalizeError(err: unknown): { code: string; message: string } {
  if (typeof err === "object" && err !== null && "code" in err && "message" in err) {
    const value = err as { code: unknown; message: unknown };
    return {
      code: String(value.code ?? "E_DRIVE_UNKNOWN"),
      message: String(value.message ?? "未知错误"),
    };
  }
  return { code: "E_DRIVE_UNKNOWN", message: String(err) };
}
