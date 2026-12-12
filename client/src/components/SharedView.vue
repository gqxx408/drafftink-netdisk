<script setup lang="ts">
import { ref } from "vue";
import { useDriveStore } from "../stores/drive";
import { formatTime } from "../utils";
import AppIcon from "./AppIcon.vue";

const store = useDriveStore();
const tab = ref<"mine" | "shared">("mine");
const chain = [
  { t: "IM 文件卡", d: "FileRef + jti", icon: "send" },
  { t: "drafftink-id", d: "RS256 / JWKS 验签", icon: "shield" },
  { t: "cap=JWT", d: "短时能力卡券", icon: "key" },
  { t: "download-url", d: "服务端签发直链", icon: "link" },
];
</script>

<template>
  <div class="toolbar">
    <span class="page-title">共享</span>
    <div class="toolbar-spacer"></div>
    <div class="seg">
      <button :class="{ on: tab === 'mine' }" @click="tab = 'mine'">我签发的</button>
      <button :class="{ on: tab === 'shared' }" @click="tab = 'shared'">共享给我</button>
    </div>
  </div>

  <div class="file-pane">
    <div class="card" style="margin-bottom: 14px">
      <h3>卡券验签链路</h3>
      <div class="card-sub">不暴露业务数据库，卡券由身份服务签发并可按 jti 撤销。</div>
      <div class="chain" style="margin-top: 14px">
        <template v-for="(node, index) in chain" :key="node.t">
          <div class="chain-node" :class="{ hl: index === 1 }">
            <div class="t"><AppIcon :name="node.icon" /> {{ node.t }}</div>
            <div class="d">{{ node.d }}</div>
          </div>
          <div v-if="index < chain.length - 1" class="chain-arrow"><AppIcon name="arrow" /></div>
        </template>
      </div>
    </div>

    <div v-if="tab === 'mine'">
      <table class="table-wide">
        <thead>
          <tr><th>文件</th><th>权限</th><th>有效期</th><th>jti</th><th>状态</th><th></th></tr>
        </thead>
        <tbody>
          <tr v-for="share in store.shares" :key="share.jti">
            <td style="color: var(--text)"><AppIcon name="file" /> {{ share.fileId }}</td>
            <td>{{ share.permission }}</td>
            <td>{{ formatTime(share.expiresAt) }}</td>
            <td class="mono">{{ share.jti.slice(0, 12) }}…</td>
            <td><span class="badge ok">有效</span></td>
            <td>
              <button class="mini-btn" title="撤销" @click="store.revokeShare(share.jti)"><AppIcon name="close" /></button>
            </td>
          </tr>
          <tr v-if="store.shares.length === 0"><td colspan="6" class="empty-detail">尚未签发卡券</td></tr>
        </tbody>
      </table>
    </div>
    <div v-else class="empty-detail">当前 API 只提供我签发的卡券；共享给我需要跨产品事件订阅。</div>
  </div>
</template>
