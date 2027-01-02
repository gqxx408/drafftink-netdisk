<script setup lang="ts">
import { useDriveStore } from "../stores/drive";
import { formatSize, formatTime } from "../utils";
import AppIcon from "./AppIcon.vue";

const store = useDriveStore();

function retention(raw: string | null): string {
  if (!raw) return "—";
  const deleted = new Date(raw);
  if (Number.isNaN(deleted.getTime())) return "—";
  const days = Math.max(0, 30 - Math.floor((Date.now() - deleted.getTime()) / 86400000));
  return `${days} 天`;
}
</script>

<template>
  <div class="toolbar">
    <span class="page-title">回收站</span>
    <div class="toolbar-spacer"></div>
    <button class="btn" @click="store.refresh()"><AppIcon name="sync" /> 刷新</button>
  </div>
  <div class="file-pane">
    <div class="note blue">
      <AppIcon name="info" />
      <div>删除与恢复先进入本地离线队列，联网重放时按 change_id 幂等；同名冲突会生成冲突副本。</div>
    </div>
    <table class="table-wide" style="margin-top: 14px">
      <thead><tr><th>名称</th><th>大小</th><th>删除时间</th><th>剩余保留</th><th></th></tr></thead>
      <tbody>
        <tr v-for="node in store.deletedNodes" :key="node.id">
          <td style="color: var(--text)"><AppIcon name="file" /> {{ node.name }}</td>
          <td>{{ formatSize(node.file?.sizeBytes) }}</td>
          <td>{{ formatTime(node.deletedAt ?? '') }}</td>
          <td>{{ retention(node.deletedAt) }}</td>
          <td>
            <button class="btn btn-sm" @click="store.queueRestore(node.id)">恢复</button>
            <button class="btn btn-sm btn-danger" @click="store.purgeNode(node.id, node.name)">
              永久删除
            </button>
          </td>
        </tr>
        <tr v-if="store.deletedNodes.length === 0"><td colspan="5" class="empty-detail">回收站为空</td></tr>
      </tbody>
    </table>
  </div>
</template>
