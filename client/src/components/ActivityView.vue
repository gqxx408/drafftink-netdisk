<script setup lang="ts">
import { computed } from "vue";
import { useDriveStore } from "../stores/drive";
import { eventDetail, eventField, formatSize, formatTime } from "../utils";
import AppIcon from "./AppIcon.vue";

const store = useDriveStore();

const stats = computed(() => [
  { label: "上传队列", num: store.uploads.length, cls: "blue" },
  { label: "进行中", num: store.activeUploadCount, cls: "amber" },
  { label: "离线操作", num: store.pending.length, cls: "green" },
  { label: "事件", num: store.events.events.length, cls: "" },
]);

function percent(localId: string, total: number): number {
  const event = store.progress[localId];
  if (!event || total === 0) return 0;
  return Math.min(100, Math.round((event.uploadedBytes / total) * 100));
}
</script>

<template>
  <div class="toolbar">
    <span class="page-title">传输与活动</span>
    <div class="toolbar-spacer"></div>
    <button class="btn" @click="store.pickAndUpload()"><AppIcon name="upload" /> 原生选择上传</button>
    <button class="btn btn-primary" @click="store.replay()"><AppIcon name="sync" /> 重放离线操作</button>
  </div>

  <div class="file-pane">
    <div class="stat-row">
      <div v-for="stat in stats" :key="stat.label" class="stat">
        <div class="num" :class="stat.cls">{{ stat.num }}</div>
        <div class="lbl">{{ stat.label }}</div>
      </div>
    </div>

    <div class="card">
      <h3>上传队列</h3>
      <div class="card-sub">分片 ETag 与 upload_id 持久化在 SQLite，重连后可续传。</div>
      <table class="table-wide" style="margin-top: 12px">
        <thead><tr><th>文件</th><th>状态</th><th>大小</th><th>进度</th><th></th></tr></thead>
        <tbody>
          <tr v-for="task in store.uploads" :key="task.localId">
            <td style="color: var(--text)">{{ task.displayName }}</td>
            <td>{{ task.status }} <span v-if="task.errorCode" class="mono">{{ task.errorCode }}</span></td>
            <td>{{ formatSize(task.sizeBytes) }}</td>
            <td>
              <div class="progress"><i :style="{ width: `${percent(task.localId, task.sizeBytes)}%` }"></i></div>
            </td>
            <td>
              <button v-if="task.status === 'failed' || task.status === 'queued'" class="btn btn-sm" @click="store.resume(task.localId)">重试</button>
              <button v-if="['uploading', 'hashing', 'completing'].includes(task.status)" class="btn btn-sm" @click="store.cancel(task.localId)">取消</button>
            </td>
          </tr>
          <tr v-if="store.uploads.length === 0"><td colspan="5" class="empty-detail">队列为空</td></tr>
        </tbody>
      </table>
    </div>

    <div class="card" style="margin-top: 14px">
      <h3>EventEnvelope outbox</h3>
      <div class="card-sub">跨产品只消费事件引用，不读取网盘业务表。</div>
      <table class="table-wide" style="margin-top: 12px">
        <thead><tr><th>event_id</th><th>时间</th><th>正文（仅 ID / 哈希 / 版本）</th></tr></thead>
        <tbody>
          <tr v-for="event in store.events.events" :key="eventField(event, 'eventId')">
            <td class="mono">{{ eventField(event, 'eventId') }}</td>
            <td>{{ formatTime(eventField(event, 'occurredAt')) }}</td>
            <td class="mono">{{ eventDetail(event) }}</td>
          </tr>
          <tr v-if="store.events.events.length === 0"><td colspan="3" class="empty-detail">暂无事件</td></tr>
        </tbody>
      </table>
    </div>
  </div>
</template>
