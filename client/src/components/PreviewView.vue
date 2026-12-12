<script setup lang="ts">
import { computed, ref, watch } from "vue";
import { useDriveStore } from "../stores/drive";
import { formatSize, formatTime } from "../utils";
import AppIcon from "./AppIcon.vue";

const store = useDriveStore();
const activeThumb = ref(0);
const pages = ["第 1 页 · 试卷首页", "第 2 页 · 解答题", "第 3 页 · 参考答案"];

const file = computed(() => store.selectedNode?.file ?? null);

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
    <span class="page-title">ODF 预览</span>
    <div class="breadcrumb"><span>我的文件</span><span class="sep">/</span><span>{{ store.selectedNode?.name ?? '未选择文件' }}</span></div>
    <div class="toolbar-spacer"></div>
    <button class="btn" :disabled="!file" @click="file && store.openShare(file.fileId, store.selectedNode?.name ?? '')">
      <AppIcon name="key" /> 签发卡券
    </button>
    <button class="btn" :disabled="!file" @click="file && store.downloadWithDialog(file.fileId, store.selectedNode?.name ?? 'download.odt', null, null)">
      <AppIcon name="download" /> 下载
    </button>
    <button class="btn btn-primary" @click="store.pushToast('讲评生成待接入', '每题一页 · 公式走 MathML', 'warn')">
      <AppIcon name="slides" /> 生成讲评课件
    </button>
  </div>

  <div v-if="!file" class="empty-detail">请先在文件列表选择一个文件</div>
  <div v-else class="preview-layout">
    <div class="thumb-rail">
      <div
        v-for="(page, index) in pages"
        :key="page"
        class="thumb"
        :class="{ on: activeThumb === index }"
        @click="activeThumb = index"
      >
        <div class="tt">{{ page }}</div>
        <template v-if="index === 0">一、选择题<br>1. …<br>2. …<br><br>二、填空题<br>17. …</template>
        <template v-else-if="index === 1">18. …<br><br>三、解答题<br>19. …<br>20. …</template>
        <template v-else>21. …<br>22. …<br><br>参考答案</template>
      </div>
      <div style="font-size: 10px; color: var(--text-faint); text-align: center; margin-top: 12px; line-height: 1.6">
        3 页<br>原型预览，不解析 content.xml
      </div>
    </div>

    <div class="paper-scroll">
      <div class="odf-page">
        <h1>2026 届高三第一次模拟考试 · 数学</h1>
        <div class="doc-sub">命题：数学教研组　｜　考试时间 120 分钟　｜　满分 150 分　｜　归档版本 v{{ store.versions.length || 1 }}</div>
        <h2>一、选择题（本大题共 12 小题，每小题 5 分）</h2>
        <p>1. 已知集合 A = {x | x<sup>2</sup> − 3x + 2 = 0}，则 A 的元素个数为（　　）</p>
        <div class="q-block">
          <span class="q-no">17.</span>
          <div class="q-body">
            设平面波归一化函数为下列形式，其中 V 为归一化体积，ω 为频率：
            <div class="math-block">
              <span>f<sub><b>k</b></sub>(x) = </span>
              <span class="frac"><span class="num">e<sup>−ikx</sup></span><span class="den"><span class="sqrt">V 2ω<sub><b>k</b></sub></span></span></span>
              <span>,</span>
              <span class="tag">math:math · content.xml</span>
            </div>
            则该表达式对应的归一化条件为（　　）
          </div>
        </div>
        <h2>二、填空题</h2>
        <div class="q-block">
          <span class="q-no">18.</span>
          <div class="q-body">
            计算积分：
            <div class="math-block">
              <span>∫<sub>0</sub><sup>1</sup></span>
              <span class="frac"><span class="num">1</span><span class="den">2π</span></span>
              <span>Γ(a + ix) Γ(b + ix) dx =</span>
              <span class="tag">math:math · content.xml</span>
            </div>
          </div>
        </div>
        <p style="text-indent: 0; color: #777; font-size: 11px; margin-top: 30px; border-top: 1px solid #ddd; padding-top: 10px">
          这是 netdisk-ui 原型的视觉模拟。真实客户端不调用 LibreOffice 重存，避免丢失 MathML。
        </p>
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
