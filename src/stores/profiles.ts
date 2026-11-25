import { defineStore } from 'pinia'
import { ref, computed } from 'vue'
import { ipc } from '@/lib/ipc'
import type { StoredProfile } from '@/lib/bindings/StoredProfile'

export const useProfiles = defineStore('profiles', () => {
  const items = ref<StoredProfile[]>([])
  const loading = ref(false)

  async function refresh() {
    loading.value = true
    try {
      items.value = await ipc.profilesList()
    } finally {
      loading.value = false
    }
  }

  const byId = computed(() => new Map(items.value.map((s) => [s.profile.id, s.profile])))

  /** Favorites first, then folders alphabetically, then name. */
  const sorted = computed(() =>
    [...items.value].sort((a, b) => {
      const fa = a.profile.favorite ? 0 : 1
      const fb = b.profile.favorite ? 0 : 1
      if (fa !== fb) return fa - fb
      const da = a.profile.folder ?? ''
      const db = b.profile.folder ?? ''
      if (da !== db) return da.localeCompare(db)
      return a.profile.name.localeCompare(b.profile.name)
    }),
  )

  const recent = computed(() =>
    items.value
      .filter((s) => s.last_used_at !== null)
      .sort((a, b) => (b.last_used_at ?? 0) - (a.last_used_at ?? 0))
      .slice(0, 5),
  )

  return { items, loading, refresh, byId, sorted, recent }
})
