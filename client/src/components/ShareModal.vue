<script setup lang="ts">
import { ref, watch } from "vue";
import { useDriveStore } from "../stores/drive";
import type { ShareView } from "../types";
import AppIcon from "./AppIcon.vue";

const store = useDriveStore();
const permission = ref("viewer");
const ttl = ref(604800);
const audience = ref("高三（1）班 · 42 人");
const issued = ref<ShareView | null>(null);

watch(
  () => store.shareTarget,
  (target) => {
    issued.value = null;
    if (target && !target.fileId) store.pushToast("未选择文件", "请先在文件列表选择文件", "warn");
  },
);

const deepLink = ref("");
async function create(): Promise<void> {
  if (!store.shareTarget?.fileId) return;
  const share = await store.createShare(
    store.shareTarget.fileId,
    store.shareTarget.name,
    permission.value,
    ttl.value,
  );
  if (!share) return;
  issued.value = share;
  deepLink.value = `drafftink://drive/open?file=${share.fileId}&cap=${share.capabilityToken}`;
}

async function copy(): Promise<void> {
  try {
    await navigator.clipboard.writeText(deepLink.value);
    store.pushToast("链接已复制", "可粘贴到 IM 生成文件卡", "ok");
  } catch {
    store.pushToast("复制失败", "请手动选择链接文本", "warn");
  }
}
</script>

<template>
  <div class="modal-backdrop" :class="{ show: Boolean(store.shareTarget) }" @click.self="store.closeShare()">
    <div class="modal" v-if="store.shareTarget">
      <div class="modal-head">
        <AppIcon name="key" />
        <h3>分享「{{ store.shareTarget.name }}」</h3>
        <button class="icon-btn x" style="margin-left: auto" @click="store.closeShare()"><AppIcon name="close" /></button>
      </div>
      <div class="modal-body">
        <div class="note blue">
          <AppIcon name="shield" />
          <div>分享走 <b>drafftink-id</b> 签发的能力卡券：短时 JWT、带 <span class="inline-code">jti</span> 可撤销；不暴露业务数据库。</div>
        </div>
        <div class="field">
          <label>受众（展示用，服务端卡券按权限与有效期签发）</label>
          <select v-model="audience">
            <option>高三（1）班 · 42 人</option>
            <option>数学教研组 · 8 人</option>
            <option>指定教师 / 学生</option>
          </select>
        </div>
        <div class="field">
          <label>权限与有效期</label>
          <div class="control">
            <select v-model="permission">
              <option value="viewer">可查看</option>
              <option value="commenter">可评论</option>
              <option value="editor">可编辑</option>
            </select>
            <select v-model.number="ttl">
              <option :value="86400">1 天</option>
              <option :value="604800">7 天</option>
              <option :value="2592000">30 天</option>
            </select>
          </div>
        </div>
        <div v-if="issued" class="section-title"><AppIcon name="link" /> 已生成</div>
        <div v-if="issued" class="code-box">
          {{ deepLink }}<br />
          jti={{ issued.jti }} · aud=drive · exp={{ ttl }}s
        </div>
      </div>
      <div class="modal-foot">
        <button class="btn" @click="store.closeShare()">取消</button>
        <button v-if="!issued" class="btn btn-primary" :disabled="!store.shareTarget.fileId" @click="create">
          <AppIcon name="key" /> 签发卡券
        </button>
        <button v-else class="btn btn-primary" @click="copy"><AppIcon name="copy" /> 复制链接</button>
      </div>
    </div>
  </div>
</template>
