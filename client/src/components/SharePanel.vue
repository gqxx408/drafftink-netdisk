<script setup lang="ts">
import { ref } from "vue";
import { api, normalizeError } from "../api";
import { useDriveStore } from "../stores/drive";
import type { ShareView } from "../types";

const store = useDriveStore();
const permission = ref("viewer");
const ttl = ref(3600);
const issued = ref<ShareView | null>(null);
const error = ref("");

async function create(): Promise<void> {
  if (!store.selectedFileId) {
    error.value = "请先在文件列表选择一个文件";
    return;
  }
  try {
    issued.value = await api.createShare(store.selectedFileId, permission.value, ttl.value);
    error.value = "";
  } catch (err) {
    error.value = normalizeError(err).message;
  }
}

async function revoke(): Promise<void> {
  if (!issued.value) return;
  await api.revokeShare(issued.value.jti);
  issued.value = null;
}
</script>

<template>
  <div>
    <p class="muted">当前文件：{{ store.selectedFileId || "未选择" }}（L3+ 禁止分享）</p>
    <div class="panel">
      <select v-model="permission">
        <option value="viewer">viewer</option>
        <option value="commenter">commenter</option>
        <option value="editor">editor</option>
      </select>
      <input v-model.number="ttl" type="number" min="60" aria-label="有效期秒数" />
      <button :disabled="!store.configured" @click="create">签发卡券</button>
      <button v-if="issued" @click="revoke">撤销</button>
    </div>
    <div v-if="error" class="error">{{ error }}</div>
    <div v-if="issued" class="token mono">{{ issued.capabilityToken }}</div>
  </div>
</template>

<style scoped>
.token { margin-top: 12px; padding: 10px; background: #10141c; border: 1px solid #2b3444; border-radius: 6px; }
.error { color: #ffb9c8; margin-top: 8px; }
</style>
