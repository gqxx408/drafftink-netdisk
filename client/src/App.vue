<script setup lang="ts">
import { ref } from "vue";
import { useDriveStore } from "./stores/drive";
import SettingsPanel from "./components/SettingsPanel.vue";
import FileList from "./components/FileList.vue";
import UploadQueue from "./components/UploadQueue.vue";
import SharePanel from "./components/SharePanel.vue";
import RecycleBin from "./components/RecycleBin.vue";
import VersionPanel from "./components/VersionPanel.vue";

const store = useDriveStore();
const tab = ref<"files" | "queue" | "share" | "versions" | "recycle">("files");
</script>

<template>
  <main class="app">
    <header class="topbar">
      <div class="brand">drafftink 校本网盘</div>
      <div class="status">
        <span :class="store.configured ? 'dot ok' : 'dot'"></span>
        {{ store.configured ? "已连接" : "未配置" }}
      </div>
    </header>

    <SettingsPanel />

    <div v-if="store.lastError" class="error">{{ store.lastError }}</div>

    <nav class="tabs">
      <button :class="{ active: tab === 'files' }" @click="tab = 'files'">文件</button>
      <button :class="{ active: tab === 'queue' }" @click="tab = 'queue'; store.refreshUploads()">
        上传队列
      </button>
      <button :class="{ active: tab === 'share' }" @click="tab = 'share'">分享</button>
      <button :class="{ active: tab === 'versions' }" @click="tab = 'versions'">版本</button>
      <button :class="{ active: tab === 'recycle' }" @click="tab = 'recycle'; store.refresh()">
        回收站
      </button>
    </nav>

    <section class="content">
      <FileList v-if="tab === 'files'" />
      <UploadQueue v-else-if="tab === 'queue'" />
      <SharePanel v-else-if="tab === 'share'" />
      <VersionPanel v-else-if="tab === 'versions'" />
      <RecycleBin v-else />
    </section>
  </main>
</template>

<style>
:root {
  font-family: "Segoe UI", "Microsoft YaHei", sans-serif;
  color: #e6e9ef;
  background: #141821;
}
* { box-sizing: border-box; }
body { margin: 0; }
.app { padding: 16px 24px 32px; }
.topbar { display: flex; justify-content: space-between; align-items: center; margin-bottom: 12px; }
.brand { font-size: 20px; font-weight: 700; }
.status { font-size: 13px; color: #9aa4b8; }
.dot { display: inline-block; width: 8px; height: 8px; border-radius: 50%; background: #7a8194; margin-right: 6px; }
.dot.ok { background: #35c07a; }
.tabs { display: flex; gap: 8px; margin: 16px 0 12px; }
.tabs button, button {
  background: #222a38; color: #e6e9ef; border: 1px solid #35405a; border-radius: 6px;
  padding: 7px 14px; cursor: pointer;
}
.tabs button.active { background: #3a65c8; border-color: #5b83e0; }
button:disabled { opacity: 0.5; cursor: default; }
input, select {
  background: #10141c; color: #e6e9ef; border: 1px solid #35405a; border-radius: 6px;
  padding: 7px 10px;
}
.error { background: #4a2230; color: #ffb9c8; padding: 9px 12px; border-radius: 6px; margin: 8px 0; font-size: 13px; }
.content { background: #1a2029; border: 1px solid #2b3444; border-radius: 10px; padding: 14px; min-height: 420px; }
.panel { display: flex; gap: 10px; flex-wrap: wrap; align-items: center; }
.row { display: flex; gap: 10px; align-items: center; padding: 8px 4px; border-bottom: 1px solid #2b3444; }
.muted { color: #8e99ad; font-size: 12px; }
.mono { font-family: Consolas, monospace; font-size: 12px; word-break: break-all; }
table { width: 100%; border-collapse: collapse; }
th, td { text-align: left; padding: 8px; border-bottom: 1px solid #2b3444; font-size: 13px; }
</style>
