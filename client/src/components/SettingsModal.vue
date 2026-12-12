<script setup lang="ts">
import { ref } from "vue";
import { useDriveStore } from "../stores/drive";
import AppIcon from "./AppIcon.vue";

const store = useDriveStore();
const baseUrl = ref("http://127.0.0.1:8080");
const token = ref("");

async function connect(): Promise<void> {
  if (!token.value) return;
  await store.configure(baseUrl.value, token.value);
  token.value = "";
}
</script>

<template>
  <div class="modal-backdrop" :class="{ show: store.settingsOpen }" @click.self="store.settingsOpen = false">
    <div class="modal" v-if="store.settingsOpen">
      <div class="modal-head">
        <AppIcon name="settings" />
        <h3>连接设置</h3>
        <button class="icon-btn x" style="margin-left: auto" @click="store.settingsOpen = false"><AppIcon name="close" /></button>
      </div>
      <div class="modal-body">
        <div class="note blue">
          <AppIcon name="lock" />
          <div>token 只在此处写入一次，由 Rust 层持有并注入请求头；前端不保存长期 token，也不读取文件字节。</div>
        </div>
        <div class="field">
          <label>服务地址</label>
          <input v-model="baseUrl" class="txt" placeholder="http://127.0.0.1:8080" />
        </div>
        <div class="field">
          <label>访问 token</label>
          <input v-model="token" class="txt" type="password" placeholder="drafftink-id 签发的短时 token" />
        </div>
        <div class="kv"><span>状态</span><span>{{ store.configured ? '已连接' : '未连接' }}</span></div>
        <div class="kv"><span>本地缓存</span><span>drive.sqlite3 · WAL</span></div>
      </div>
      <div class="modal-foot">
        <button class="btn" @click="store.settingsOpen = false">取消</button>
        <button class="btn btn-primary" :disabled="!token" @click="connect">连接</button>
      </div>
    </div>
  </div>
</template>
