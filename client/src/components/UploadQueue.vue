<script setup lang="ts">
import { computed } from "vue";
import { useDriveStore } from "../stores/drive";

const store = useDriveStore();
const tasks = computed(() => store.uploads);

function percent(taskId: string, total: number): number {
  const event = store.progress[taskId];
  if (!event || total === 0) return 0;
  return Math.min(100, Math.round((event.uploadedBytes / total) * 100));
}
</script>

<template>
  <div>
    <div class="panel toolbar">
      <button @click="store.refreshUploads()">刷新队列</button>
      <span class="muted">{{ tasks.filter((t) => t.status === 'uploading').length }} 个进行中</span>
    </div>
    <table>
      <thead>
        <tr><th>文件</th><th>状态</th><th>敏感级</th><th>进度</th><th>操作</th></tr>
      </thead>
      <tbody>
        <tr v-for="task in tasks" :key="task.localId">
          <td>{{ task.displayName }}</td>
          <td>{{ task.status }} <span v-if="task.errorCode" class="muted">{{ task.errorCode }}</span></td>
          <td>{{ task.sensitivity.toUpperCase() }}</td>
          <td>
            <div class="bar"><div :style="{ width: `${percent(task.localId, task.sizeBytes)}%` }"></div></div>
          </td>
          <td>
            <button
              v-if="task.status === 'failed' || task.status === 'queued'"
              @click="store.resume(task.localId)"
            >重试</button>
            <button
              v-if="['uploading', 'hashing', 'completing'].includes(task.status)"
              @click="store.cancel(task.localId)"
            >取消</button>
          </td>
        </tr>
        <tr v-if="tasks.length === 0"><td colspan="5" class="muted">暂无上传任务</td></tr>
      </tbody>
    </table>
  </div>
</template>

<style scoped>
.toolbar { margin-bottom: 10px; }
.bar { width: 160px; height: 8px; background: #10141c; border-radius: 4px; overflow: hidden; }
.bar div { height: 100%; background: #3a65c8; }
</style>
