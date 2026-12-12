<script setup lang="ts">
import { useDriveStore } from "../stores/drive";
import { formatSize } from "../utils";
import AppIcon from "./AppIcon.vue";

const store = useDriveStore();

function percent(localId: string, total: number): number {
  const event = store.progress[localId];
  if (!event || total === 0) return 0;
  return Math.min(100, Math.round((event.uploadedBytes / total) * 100));
}

function isDone(status: string): boolean {
  return status === "done" || status === "cancelled";
}
</script>

<template>
  <div class="upload-flyout" :class="{ show: store.uploadFlyoutOpen }">
    <div class="uf-head">
      <AppIcon name="upload" /> 上传队列
      <button class="icon-btn x" style="width: 26px; height: 26px; margin-left: auto" @click="store.uploadFlyoutOpen = false">
        <AppIcon name="close" />
      </button>
    </div>
    <div class="uf-list">
      <div v-for="task in store.uploads" :key="task.localId" class="uf-item">
        <AppIcon name="file" />
        <div class="meta">
          <div class="fn">{{ task.displayName }}</div>
          <div class="progress"><i :style="{ width: `${percent(task.localId, task.sizeBytes)}%` }"></i></div>
          <div class="sub">{{ formatSize(task.sizeBytes) }} · {{ task.status }}</div>
        </div>
        <AppIcon v-if="task.status === 'done'" name="check" />
        <button v-else-if="task.status === 'failed'" class="btn btn-sm" @click="store.resume(task.localId)">重试</button>
        <button v-else-if="!isDone(task.status)" class="btn btn-sm btn-ghost" @click="store.cancel(task.localId)">取消</button>
      </div>
      <div v-if="store.uploads.length === 0" class="empty-detail">队列为空</div>
    </div>
    <div class="uf-foot">
      <button class="btn btn-sm btn-ghost" @click="store.uploadFlyoutOpen = false">关闭</button>
      <button class="btn btn-sm" @click="store.uploads.filter((t) => t.status === 'done').forEach((t) => store.cancel(t.localId))">
        清理已完成
      </button>
    </div>
  </div>
</template>
