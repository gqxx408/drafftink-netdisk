<script setup lang="ts">
import { ref } from "vue";
import { useDriveStore } from "../stores/drive";

const store = useDriveStore();
const baseUrl = ref("http://127.0.0.1:8080");
const token = ref("");
const relativePath = ref("");
const parentId = ref("");
const versionOf = ref("");
const sensitivity = ref("l1");

async function connect(): Promise<void> {
  await store.configure(baseUrl.value, token.value);
  token.value = "";
}

async function pick(): Promise<void> {
  const names = await store.pickUploadFiles();
  if (names.length > 0) relativePath.value = names[0] ?? "";
}

async function upload(): Promise<void> {
  if (!relativePath.value) return;
  await store.uploadFile(
    relativePath.value,
    parentId.value || null,
    sensitivity.value,
    versionOf.value || null,
  );
  relativePath.value = "";
  versionOf.value = "";
}
</script>

<template>
  <section class="settings">
    <div class="panel">
      <input v-model="baseUrl" aria-label="服务地址" placeholder="服务地址" />
      <input v-model="token" type="password" aria-label="访问 token" placeholder="访问 token（只写入 Rust 层）" />
      <button :disabled="!token" @click="connect">连接</button>
      <button @click="store.refresh()">刷新文件</button>
      <button @click="store.loadPending(); store.replay()">重放离线操作</button>
      <span class="muted">待重放 {{ store.pending.length }} 条</span>
    </div>
    <div class="panel upload">
      <button @click="pick">原生选择文件</button>
      <select v-model="relativePath" aria-label="本地文件">
        <option value="">选择上传目录中的文件</option>
        <option v-for="file in store.localFiles" :key="file" :value="file">{{ file }}</option>
      </select>
      <input v-model="relativePath" aria-label="相对路径" placeholder="或输入相对路径" />
      <select v-model="sensitivity" aria-label="敏感级">
        <option value="l1">L1 普通</option>
        <option value="l2">L2 班级</option>
        <option value="l3">L3 加密+双复核</option>
        <option value="l4">L4 高敏</option>
      </select>
      <input v-model="parentId" aria-label="父目录 ID" placeholder="父目录 ID（可选）" />
      <input v-model="versionOf" aria-label="续写版本" placeholder="续写版本 fileId（可选）" />
      <button :disabled="!store.configured || !relativePath" @click="upload">上传</button>
    </div>
  </section>
</template>

<style scoped>
.settings { background: #1a2029; border: 1px solid #2b3444; border-radius: 10px; padding: 12px; }
.upload { margin-top: 10px; }
input[type="password"] { width: 300px; }
</style>
