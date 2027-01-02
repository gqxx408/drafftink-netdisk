export type Sensitivity = "l1" | "l2" | "l3" | "l4";
export type NodeKind = "dir" | "file";
export type UploadStatus =
  | "queued"
  | "hashing"
  | "uploading"
  | "completing"
  | "done"
  | "failed"
  | "cancelled";

export interface FileRef {
  fileId: string;
  objectKey: string;
  contentHash: string;
  sizeBytes: number;
  mime: string;
  versionId?: string | null;
}

export interface NodeView {
  id: string;
  parentId: string | null;
  kind: NodeKind;
  name: string;
  ownerId: string;
  file: FileRef | null;
  sensitivity: Sensitivity;
  deletedAt: string | null;
  createdAt: string;
  updatedAt: string;
}

export interface UploadPartState {
  partNumber: number;
  etag: string | null;
}

export interface UploadTask {
  localId: string;
  relativePath: string;
  displayName: string;
  parentId: string | null;
  contentHash: string;
  sizeBytes: number;
  mime: string;
  sensitivity: Sensitivity;
  versionOf: string | null;
  deviceId: string;
  changeId: string;
  uploadId: string | null;
  partSize: number;
  partCount: number;
  parts: UploadPartState[];
  status: UploadStatus;
  errorCode: string | null;
  createdAt: string;
  updatedAt: string;
}

export interface ProgressEvent {
  taskId: string;
  status: UploadStatus;
  uploadedBytes: number;
  totalBytes: number;
  message: string;
}

export interface ShareView {
  jti: string;
  fileId: string;
  capabilityToken: string;
  permission: string;
  expiresAt: string;
}

export interface FileVersion {
  chainId: string;
  version: number;
  fileId: string;
  sensitivity: Sensitivity;
  contentHash: string;
  sizeBytes: number;
  mime: string;
  s3VersionId: string | null;
  createdBy: string;
  createdAt: string;
}

export interface EventPage {
  events: Record<string, unknown>[];
  nextCursor: string | null;
}

export interface QuotaView {
  schoolId: string;
  ownerId: string;
  role: string;
  quotaBytes: number;
  usedBytes: number;
  reservedBytes: number;
  availableBytes: number;
  fileCount: number;
  pendingUploadCount: number;
}

export interface PurgeStats {
  purgedNodes: number;
  deletedObjects: number;
  freedBytes: number;
}

export interface PendingOp {
  id: string;
  kind: string;
  nodeId: string;
  payload: Record<string, unknown>;
  createdAt: string;
}

export interface CommandError {
  code: string;
  message: string;
}
