<script setup lang="ts">
import { useDriveStore } from "../stores/drive";

const store = useDriveStore();
</script>

<template>
  <div>
    <div class="panel toolbar">
      <button @click="store.refresh()">刷新回收站</button>
      <span class="muted">{{ store.deletedNodes.length }} 项</span>
    </div>
    <table>
      <thead><tr><th>名称</th><th>删除时间</th><th>操作</th></tr></thead>
      <tbody>
        <tr v-for="node in store.deletedNodes" :key="node.id">
          <td>{{ node.name }}</td>
          <td class="muted">{{ node.deletedAt }}</td>
          <td><button @click="store.queueRestore(node.id)">恢复</button></td>
        </tr>
        <tr v-if="store.deletedNodes.length === 0"><td colspan="3" class="muted">回收站为空</td></tr>
      </tbody>
    </table>
  </div>
</template>

<style scoped>
.toolbar { margin-bottom: 10px; }
</style>
