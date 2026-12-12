<script setup lang="ts">
import { ref } from "vue";
import { useDriveStore } from "../stores/drive";

const store = useDriveStore();
const reviewerToken = ref("");
const targetName = ref("");

async function downloadVersion(version: number): Promise<void> {
  if (!store.selectedFileId) return;
  await store.downloadFile(
    store.selectedFileId,
    targetName.value || `v${version}.bin`,
    version,
    reviewerToken.value || null,
  );
}

async function downloadVersionAs(version: number): Promise<void> {
  if (!store.selectedFileId) return;
  await store.downloadWithDialog(
    store.selectedFileId,
    `v${version}.bin`,
    version,
    reviewerToken.value || null,
  );
}
</script>

<template>
  <div>
    <p class="muted">当前文件：{{ store.selectedFileId || "未选择" }}</p>
    <div class="panel toolbar">
      <input v-model="reviewerToken" type="password" placeholder="L3+ 复核人 token" />
      <input v-model="targetName" placeholder="下载文件名" />
      <button :disabled="!store.selectedFileId" @click="store.loadVersions(store.selectedFileId)">加载版本</button>
    </div>
    <table>
      <thead><tr><th>版本</th><th>文件 ID</th><th>哈希</th><th>敏感级</th><th>操作</th></tr></thead>
      <tbody>
        <tr v-for="version in store.versions" :key="version.version">
          <td>v{{ version.version }}</td>
          <td class="mono">{{ version.fileId }}</td>
          <td class="muted">{{ version.contentHash.slice(0, 12) }}…</td>
          <td>{{ version.sensitivity.toUpperCase() }}</td>
          <td>
            <button @click="store.activate(version.fileId, version.version)">激活</button>
            <button @click="downloadVersion(version.version)">下载</button>
            <button @click="downloadVersionAs(version.version)">另存为</button>
          </td>
        </tr>
        <tr v-if="store.versions.length === 0"><td colspan="5" class="muted">暂无版本</td></tr>
      </tbody>
    </table>
  </div>
</template>

<style scoped>
.toolbar { margin-bottom: 10px; }
</style>
