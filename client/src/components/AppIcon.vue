<script setup lang="ts">
withDefaults(defineProps<{ name: string; size?: "sm" | "lg" | "xl" }>(), { size: "sm" });
</script>

<template>
  <svg class="i" :class="size === 'sm' ? '' : size" aria-hidden="true">
    <use :href="`#i-${name}`" />
  </svg>
</template>
