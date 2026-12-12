<script setup lang="ts">
import { computed } from "vue";
import { useDriveStore } from "../stores/drive";
import { eventDetail, eventField, formatTime } from "../utils";
import AppIcon from "./AppIcon.vue";

const store = useDriveStore();

const groups = computed(() => {
  const map = new Map<string, Record<string, unknown>[]>();
  for (const event of store.events.events) {
    const raw = eventField(event, "occurredAt");
    const day = raw.slice(0, 10) || "未知日期";
    map.set(day, [...(map.get(day) ?? []), event]);
  }
  return [...map.entries()].map(([date, items]) => ({ date, items }));
});
</script>

<template>
  <div class="toolbar">
    <span class="page-title">最近</span>
    <div class="toolbar-spacer"></div>
    <button class="btn" @click="store.loadEvents()"><AppIcon name="sync" /> 刷新活动</button>
  </div>
  <div class="file-pane">
    <div class="note blue">
      <AppIcon name="shield" />
      <div>事件正文仅含 ID / 哈希 / 版本，敏感级与文件名不进入事件，也不进搜索索引。</div>
    </div>
    <div v-for="group in groups" :key="group.date" class="timeline-group" style="margin-top: 16px">
      <div class="timeline-date">{{ group.date }}</div>
      <div v-for="event in group.items" :key="eventField(event, 'eventId')" class="timeline-item">
        <span class="file-ico"><AppIcon name="activity" /></span>
        <div style="min-width: 0">
          <div style="color: var(--text)">{{ eventField(event, 'eventId') }}</div>
          <div class="sub">{{ eventDetail(event) }}</div>
        </div>
        <span class="time">{{ formatTime(eventField(event, 'occurredAt')) }}</span>
      </div>
    </div>
    <div v-if="groups.length === 0" class="empty-detail">暂无活动事件</div>
  </div>
</template>
