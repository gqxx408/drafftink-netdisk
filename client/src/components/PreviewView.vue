<script setup lang="ts">
import { computed, watch } from "vue";
import { useDriveStore } from "../stores/drive";
import { formatSize, formatTime, iconForName } from "../utils";
import AppIcon from "./AppIcon.vue";

const store = useDriveStore();
const file = computed(() => store.selectedNode?.file ?? null);

function downloadAndOpen(): void {
  if (!file.value) return;
  void store.downloadAndOpen(
    file.value.fileId,
    store.selectedNode?.name ?? "download.bin",
    null,
    null,
  );
}

watch(
  () => store.selectedNodeId,
  (id) => {
    const node = store.nodes.find((item) => item.id === id);
    if (node?.file) void store.loadVersions(node.file.fileId);
  },
  { immediate: true },
);
</script>

<template>
  <div class="toolbar">
    <span class="page-title">预览 / 详情</span>
    <div class="breadcrumb"><span>我的文件</span><span class="sep">/</span><span>{{ store.selectedNode?.name ?? '未选择文件' }}</span></div>
    <div class="toolbar-spacer"></div>
    <button class="btn" :disabled="!file" @click="file && store.openShare(file.fileId, store.selectedNode?.name ?? '')">
      <AppIcon name="key" /> 签发卡券
    </button>
    <button class="btn" :disabled="!file" @click="file && store.downloadWithDialog(file.fileId, store.selectedNode?.name ?? 'download.bin', null, null)">
      <AppIcon name="download" /> 另存为
    </button>
    <button class="btn btn-primary" :disabled="!file" @click="downloadAndOpen">
      <AppIcon name="doc" /> 下载并打开
    </button>
  </div>

  <div v-if="!file" class="empty-detail">请先在文件列表选择一个文件</div>
  <div v-else class="preview-layout">
    <div class="paper-scroll">
      <div class="odf-page" style="text-align: center">
        <AppIcon :name="iconForName(store.selectedNode?.name ?? '')" size="lg" />
        <h3 style="margin: 12px 0 4px">{{ store.selectedNode?.name }}</h3>
        <div class="doc-sub">{{ file.mime }} · {{ formatSize(file.sizeBytes) }} · 敏感级 {{ store.selectedNode?.sensitivity.toUpperCase() }}</div>
        <p style="color: #555; font-size: 12px; line-height: 1.8; margin: 18px 0">
          客户端不在窗口内渲染文件正文：字节只在 Rust 层解密落盘（L3+ 同样），
          预览通过系统默认程序打开，不经过前端 IPC，也不把字节交给网页。
        </p>
        <button class="btn btn-primary" @click="downloadAndOpen">
          <AppIcon name="doc" /> 下载并打开
        </button>
        <div class="render-note" style="margin-top: 14px">
          ODF/MathML 原生渲染与讲评课件生成随 M4 深链接入；缩略图与水印预览待服务端图像管线。
        </div>
      </div>
    </div>

    <aside class="preview-side">
      <div class="detail-head">
        <span class="file-ico odt"><AppIcon name="doc" size="lg" /></span>
        <div>
          <h3>{{ store.selectedNode?.name }}</h3>
          <div class="sub">{{ store.selectedNode?.ownerId }} · {{ formatTime(store.selectedNode?.updatedAt ?? '') }}</div>
        </div>
      </div>
      <div class="detail-sec">
        <h4>归档与验收</h4>
        <div class="kv"><span>大小</span><span>{{ formatSize(file.sizeBytes) }}</span></div>
        <div class="kv"><span>格式</span><span>{{ file.mime }}</span></div>
        <div class="kv"><span>SHA256</span><span class="mono">{{ file.contentHash.slice(0, 12) }}…</span></div>
        <div class="kv"><span>敏感级</span><span>{{ store.selectedNode?.sensitivity.toUpperCase() }}</span></div>
        <div class="kv"><span>对象 Key</span><span class="mono">{{ file.objectKey.slice(0, 16) }}…</span></div>
      </div>
      <div class="detail-sec">
        <h4>版本历史</h4>
        <div v-for="version in store.versions" :key="version.version" class="version">
          <span class="vtag">v{{ version.version }}</span>
          <div class="vmeta">{{ formatTime(version.createdAt) }} · {{ formatSize(version.sizeBytes) }}<br>{{ version.createdBy }}</div>
          <button class="btn btn-sm" @click="store.activate(version.fileId, version.version)">激活</button>
        </div>
        <div v-if="store.versions.length === 0" class="sub">暂无版本记录</div>
      </div>
      <div class="detail-sec">
        <h4>深链操作</h4>
        <div class="action-list">
          <button @click="store.pushToast('深链待接入', 'drafftink://homework/assign?file=…', 'warn')"><AppIcon name="send" /> 发送到作业 <span class="tail">homework</span></button>
          <button @click="store.pushToast('深链待接入', 'drafftink://notes/import?ticket=…', 'warn')"><AppIcon name="board" /> 插入到白板 <span class="tail">drn</span></button>
          <button @click="store.pushToast('讲评生成待接入', '每题一页 · 公式走 MathML', 'warn')"><AppIcon name="slides" /> 作为试卷讲评 <span class="tail">sharing</span></button>
        </div>
        <div class="render-note">深链走 drafftink:// 协议，携带 FileRef + jti，不携带文件正文。</div>
      </div>
    </aside>
  </div>
</template>
