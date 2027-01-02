<script setup lang="ts">
import { computed, inject, ref } from "vue";
import { useDriveStore, type PageKey } from "../stores/drive";
import { openContextMenuKey } from "../injection";
import { formatSize, formatTime, iconClassForName, iconForName } from "../utils";
import AppIcon from "./AppIcon.vue";
import type { NodeView } from "../types";

const emit = defineEmits<{ "open-page": [page: PageKey] }>();
const store = useDriveStore();
const openContextMenu = inject(openContextMenuKey, () => undefined);
const dragOver = ref(false);

const rows = computed(() => store.searchResults ?? store.filteredNodes);
const searching = computed(() => store.searchResults !== null);

function isSelected(id: string): boolean {
  return store.selectedIds.includes(id);
}

function select(node: NodeView, event?: MouseEvent): void {
  store.toggleSelect(node.id, Boolean(event?.ctrlKey || event?.metaKey));
}

function hasCap(node: NodeView): boolean {
  return Boolean(node.file && store.shares.some((share) => share.fileId === node.file?.fileId));
}

function onContext(event: MouseEvent, node: NodeView): void {
  store.toggleSelect(node.id, false);
  openContextMenu(event.clientX, event.clientY, node);
}

function onDrop(): void {
  dragOver.value = false;
  void store.pickAndUpload();
}

function openPreview(node: NodeView): void {
  store.selectedNodeId = node.id;
  emit("open-page", "preview");
}
</script>

<template>
  <div class="toolbar">
    <span class="page-title">我的文件</span>
    <div class="breadcrumb">
      <a v-if="searching" href="#" @click.prevent="store.clearSearch()">
        搜索「{{ store.search }}」· {{ rows.length }} 条结果 · 清除
      </a>
      <a v-else href="#" @click.prevent="store.clearSearch()">我的文件</a>
    </div>
    <div class="toolbar-spacer"></div>
    <div class="seg">
      <button :class="{ on: store.viewMode === 'list' }" title="列表视图" @click="store.viewMode = 'list'">
        <AppIcon name="list" />
      </button>
      <button :class="{ on: store.viewMode === 'grid' }" title="网格视图" @click="store.viewMode = 'grid'">
        <AppIcon name="grid" />
      </button>
    </div>
    <button class="btn" @click="store.detailVisible = !store.detailVisible"><AppIcon name="info" /> 详情</button>
    <button class="btn btn-primary" @click="store.pickAndUpload()"><AppIcon name="upload" /> 上传</button>
  </div>

  <div v-if="store.selectedIds.length" class="selection-bar show">
    <AppIcon name="check" /> 已选中 <strong>{{ store.selectedIds.length }}</strong> 项
    <button class="btn btn-sm" @click="store.selectedNodes.find((n) => n.file) && store.openShare(store.selectedNode?.file?.fileId ?? '', store.selectedNode?.name ?? '')">
      <AppIcon name="key" /> 批量分享
    </button>
    <button class="btn btn-sm btn-ghost" @click="store.clearSelection()">取消选择</button>
  </div>

  <div class="content-row">
    <div
      class="file-pane"
      @dragover.prevent="dragOver = true"
      @dragleave="dragOver = false"
      @drop.prevent="onDrop"
    >
      <div class="drop-overlay" :class="{ show: dragOver }">
        <div class="inner">
          <AppIcon name="upload" size="xl" />
          <div>松开即可通过原生对话框上传</div>
          <div style="font-size: 11px; color: var(--text-dim)">Rust 层复制文件并计算 SHA-256</div>
        </div>
      </div>

      <table v-if="store.viewMode === 'list'" class="file-table">
        <thead>
          <tr>
            <th style="width: 28px">
              <input
                type="checkbox"
                class="cb"
                :checked="store.selectedIds.length === rows.length && rows.length > 0"
                @change="store.selectedIds.length === rows.length ? store.clearSelection() : store.selectAll()"
              />
            </th>
            <th>名称</th>
            <th style="width: 100px">大小</th>
            <th style="width: 150px">修改时间</th>
            <th style="width: 120px">标记</th>
            <th style="width: 90px"></th>
          </tr>
        </thead>
        <tbody>
          <tr
            v-for="node in rows"
            :key="node.id"
            :class="{ sel: isSelected(node.id) }"
            @click="select(node, $event)"
            @dblclick="openPreview(node)"
            @contextmenu.prevent="onContext($event, node)"
          >
            <td>
              <input
                type="checkbox"
                class="cb"
                :checked="isSelected(node.id)"
                @click.stop
                @change="store.toggleSelect(node.id, true)"
              />
            </td>
            <td class="name-cell">
              <div class="name-wrap">
                <span class="file-ico" :class="iconClassForName(node.name, node.kind === 'dir')">
                  <AppIcon :name="iconForName(node.name, node.kind === 'dir')" />
                </span>
                <div style="min-width: 0">
                  <div class="file-name">{{ node.name }}</div>
                  <div class="sub">{{ node.ownerId }} · {{ node.sensitivity.toUpperCase() }}</div>
                </div>
              </div>
            </td>
            <td>{{ node.kind === 'dir' ? '—' : formatSize(node.file?.sizeBytes) }}</td>
            <td>{{ formatTime(node.updatedAt) }}</td>
            <td>
              <div class="chip-row">
                <span v-if="node.sensitivity === 'l3' || node.sensitivity === 'l4'" class="badge warn">{{ node.sensitivity.toUpperCase() }}</span>
                <span v-if="hasCap(node)" class="badge cap">卡券</span>
              </div>
            </td>
            <td>
              <div class="row-actions">
                <button
                  v-if="node.file"
                  class="mini-btn"
                  title="分享"
                  @click.stop="store.openShare(node.file!.fileId, node.name)"
                >
                  <AppIcon name="share" />
                </button>
                <button class="mini-btn" title="更多" @click.stop="onContext($event, node)"><AppIcon name="dots" /></button>
              </div>
            </td>
          </tr>
          <tr v-if="rows.length === 0"><td colspan="6" class="empty-detail">没有匹配的文件</td></tr>
        </tbody>
      </table>

      <div v-else class="file-grid">
        <div
          v-for="node in rows"
          :key="node.id"
          class="file-card"
          :class="{ sel: isSelected(node.id) }"
          @click="select(node, $event)"
          @dblclick="openPreview(node)"
          @contextmenu.prevent="onContext($event, node)"
        >
          <div class="file-ico" :class="iconClassForName(node.name, node.kind === 'dir')">
            <AppIcon :name="iconForName(node.name, node.kind === 'dir')" />
          </div>
          <span class="file-name">{{ node.name }}</span>
          <span class="sub">{{ node.kind === 'dir' ? '目录' : formatSize(node.file?.sizeBytes) }} · {{ formatTime(node.updatedAt) }}</span>
          <div class="badges">
            <span v-if="hasCap(node)" class="badge cap">卡券</span>
          </div>
        </div>
      </div>

      <div class="footer-hint">
        单击选中，Ctrl/单击多选，右键唤起深链与能力卡券操作；拖入文件会通过原生对话框加入上传队列。
      </div>
    </div>

    <aside v-if="store.detailVisible" class="detail-pane">
      <template v-if="store.selectedNode">
        <div class="detail-head">
          <span class="file-ico" :class="iconClassForName(store.selectedNode.name, store.selectedNode.kind === 'dir')">
            <AppIcon :name="iconForName(store.selectedNode.name, store.selectedNode.kind === 'dir')" />
          </span>
          <div style="min-width: 0">
            <h3>{{ store.selectedNode.name }}</h3>
            <div class="sub">{{ store.selectedNode.ownerId }} · {{ formatTime(store.selectedNode.updatedAt) }}</div>
          </div>
        </div>
        <div class="detail-sec">
          <h4>属性</h4>
          <div class="kv"><span>大小</span><span>{{ formatSize(store.selectedNode.file?.sizeBytes) }}</span></div>
          <div class="kv"><span>敏感级</span><span>{{ store.selectedNode.sensitivity.toUpperCase() }}</span></div>
          <div class="kv"><span>哈希</span><span class="mono">{{ store.selectedNode.file?.contentHash.slice(0, 12) ?? '—' }}…</span></div>
          <div class="kv"><span>父目录</span><span class="mono">{{ store.selectedNode.parentId ?? '根' }}</span></div>
        </div>
        <div class="detail-sec">
          <h4>操作</h4>
          <div class="action-list">
            <button @click="openPreview(store.selectedNode)"><AppIcon name="eye" /> 预览 / 详情</button>
            <button v-if="store.selectedNode.file" @click="store.openShare(store.selectedNode.file!.fileId, store.selectedNode.name)">
              <AppIcon name="key" /> 分享（能力卡券）
            </button>
            <button v-if="store.selectedNode.file" @click="store.downloadWithDialog(store.selectedNode.file!.fileId, store.selectedNode.name, null, null)">
              <AppIcon name="download" /> 下载
            </button>
            <button @click="store.queueDelete(store.selectedNode.id)"><AppIcon name="trash" /> 移到回收站</button>
          </div>
        </div>
        <div class="detail-sec">
          <h4>归档边界</h4>
          <div class="note"><AppIcon name="warn" /><div>产品导出的 ODF 直接归档，<b>不得经过 LibreOffice 重存</b>——重存会丢失 MathML 公式。</div></div>
        </div>
      </template>
      <div v-else class="empty-detail">
        <AppIcon name="file" size="xl" />
        <div style="margin-top: 10px">选择文件查看详情</div>
        <div style="margin-top: 6px; font-size: 11px">右键可唤起深链与卡券操作</div>
      </div>
    </aside>
  </div>
</template>
