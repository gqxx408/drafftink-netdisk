<script setup lang="ts">
import { computed, ref } from "vue";
import { useDriveStore } from "../stores/drive";
import type { NodeView } from "../types";

const store = useDriveStore();
const scrollTop = ref(0);
const reviewerToken = ref("");
const targetName = ref("downloaded.bin");
const rowHeight = 46;
const viewport = 420;

const rows = computed(() => store.activeNodes);
const start = computed(() => Math.max(0, Math.floor(scrollTop.value / rowHeight) - 4));
const end = computed(() => Math.min(rows.value.length, start.value + Math.ceil(viewport / rowHeight) + 8));
const visible = computed(() => rows.value.slice(start.value, end.value));

function select(node: NodeView): void {
  store.selectedNodeId = node.id;
  if (node.file) {
    store.selectedFileId = node.file.fileId;
    store.loadVersions(node.file.fileId);
  }
}

async function download(node: NodeView): Promise<void> {
  if (!node.file) return;
  await store.downloadFile(
    node.file.fileId,
    targetName.value || node.name,
    null,
    reviewerToken.value || null,
  );
}

async function downloadAs(node: NodeView): Promise<void> {
  if (!node.file) return;
  await store.downloadWithDialog(
    node.file.fileId,
    node.name,
    null,
    reviewerToken.value || null,
  );
}
</script>

<template>
  <div>
    <div class="panel toolbar">
      <input v-model="reviewerToken" type="password" placeholder="L3+ 复核人 token（可选）" />
      <input v-model="targetName" placeholder="下载文件名" />
      <button @click="store.refresh()">刷新</button>
      <button @click="store.refreshCached()">离线缓存</button>
      <span class="muted">{{ rows.length }} 个节点</span>
    </div>
    <div class="viewport" @scroll="scrollTop = ($event.target as HTMLElement).scrollTop">
      <div :style="{ height: `${rows.length * rowHeight}px`, position: 'relative' }">
        <div
          v-for="(node, index) in visible"
          :key="node.id"
          class="row"
          :style="{ position: 'absolute', top: `${(start + index) * rowHeight}px`, height: `${rowHeight}px`, width: '100%' }"
          :class="{ selected: store.selectedNodeId === node.id }"
          @click="select(node)"
        >
          <span class="kind">{{ node.kind === "dir" ? "📁" : "📄" }}</span>
          <span class="name">{{ node.name }}</span>
          <span class="tag">{{ node.sensitivity.toUpperCase() }}</span>
          <span class="muted">{{ node.file ? `${Math.round(node.file.sizeBytes / 1024)} KB` : "目录" }}</span>
          <button v-if="node.file" @click.stop="download(node)">下载</button>
          <button v-if="node.file" @click.stop="downloadAs(node)">另存为</button>
          <button v-if="node.file" @click.stop="store.queueDelete(node.id)">删除</button>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.toolbar { margin-bottom: 10px; }
.viewport { height: 420px; overflow-y: auto; border: 1px solid #2b3444; border-radius: 8px; }
.row { display: flex; align-items: center; gap: 12px; border-bottom: 1px solid #252d3b; cursor: pointer; }
.row.selected { background: #24304a; }
.row:hover { background: #202838; }
.name { flex: 1; }
.kind { width: 24px; }
.tag { color: #8fb8ff; font-size: 12px; }
</style>
