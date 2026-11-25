<script setup lang="ts">
// KeyHarbor mark (the original artwork on its navy tile).
withDefaults(defineProps<{ size?: number }>(), { size: 16 })
</script>

<template>
  <img src="/logo.png" alt="" aria-hidden="true" class="shrink-0" :width="size" :height="size" :style="{ width: `${size}px`, height: `${size}px` }" />
</template>
