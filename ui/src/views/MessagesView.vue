<template>
  <div class="flex flex-col h-full min-h-0 overflow-hidden">
    <div
      v-if="tabs.length > 0"
      class="message-tabs flex flex-none items-end gap-1 overflow-x-auto border-b border-base-300 bg-base-200/70 px-2 pt-1"
      role="tablist"
      :aria-label="t.messages.title"
    >
      <div
        v-for="tab in tabs"
        :key="tab.key"
        class="group flex min-w-0 max-w-64 flex-none items-center rounded-t-md border border-b-0 transition-colors"
        :class="tab.key === activeKey
          ? 'border-base-300 bg-base-100 text-primary'
          : 'border-transparent text-base-content/65 hover:bg-base-100/70 hover:text-base-content'"
      >
        <button
          type="button"
          role="tab"
          :aria-selected="tab.key === activeKey"
          class="flex h-8 min-w-0 items-center px-3 py-1"
          :class="tab.key === activeKey ? 'font-medium' : ''"
          :title="`${tab.cluster} / ${tab.topic}`"
          :data-message-tab="tab.topic"
          @click="activateTab(tab)"
        >
          <span class="max-w-48 truncate font-mono text-xs">{{ tab.topic }}</span>
        </button>
        <button
          type="button"
          class="btn btn-ghost btn-xs mr-1 h-5 min-h-0 w-5 flex-none rounded-full p-0 text-base-content/40 hover:bg-base-300 hover:text-base-content"
          :aria-label="`${t.messages.close} ${tab.topic}`"
          :title="t.messages.close"
          @click="closeTab(tab)"
        >
          <svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.8" stroke="currentColor" class="h-3 w-3">
            <path stroke-linecap="round" stroke-linejoin="round" d="M6 18 18 6M6 6l12 12" />
          </svg>
        </button>
      </div>
    </div>

    <div class="min-h-0 flex-1">
      <MessageQueryTool
        v-for="tab in tabs"
        v-show="tab.key === activeKey"
        :key="tab.key"
        :cluster="tab.cluster"
        :topic="tab.topic"
        :partition="tab.partition"
        :active="tab.key === activeKey"
        class="h-full"
        @navigate="handleNavigate"
        @partition-change="handlePartitionChange"
      />
      <MessageQueryTool
        v-if="!activeTab"
        :key="`empty-${currentCluster}`"
        :cluster="currentCluster"
        topic=""
        class="h-full"
        @navigate="handleNavigate"
      />
    </div>
  </div>
</template>

<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import MessageQueryTool from '@/components/MessageQueryTool.vue';
import { useLanguageStore } from '@/stores/language';
import {
  closeMessageTab,
  getMessageTabKey,
  openMessageTab,
  type MessageTab,
} from '@/utils/message-tabs';

const route = useRoute();
const router = useRouter();
const languageStore = useLanguageStore();
const t = computed(() => languageStore.t);

const tabs = ref<MessageTab[]>([]);
const activeKey = ref('');
const activeTab = computed(() => tabs.value.find((tab) => tab.key === activeKey.value) ?? null);
const currentCluster = computed(() => typeof route.query.cluster === 'string' ? route.query.cluster : '');

function tabRouteQuery(tab: MessageTab): Record<string, string> {
  return {
    cluster: tab.cluster,
    topic: tab.topic,
    ...(tab.partition === 'all' ? {} : { partition: String(tab.partition) }),
  };
}

// All sidebar, top-search, context-menu and browser-history entries converge here.
watch(
  () => [route.path, route.query.cluster, route.query.topic, route.query.partition],
  () => {
    if (route.path !== '/messages') return;

    const { cluster, topic, partition } = route.query;
    if (typeof cluster !== 'string' || !cluster || typeof topic !== 'string' || !topic) {
      activeKey.value = '';
      return;
    }

    const result = openMessageTab(tabs.value, cluster, topic, partition);
    tabs.value = result.tabs;
    activeKey.value = result.activeKey;
  },
  { immediate: true },
);

function activateTab(tab: MessageTab) {
  activeKey.value = tab.key;
  // Tab switching is view state, not a new page in browser history.
  void router.replace({ path: '/messages', query: tabRouteQuery(tab) });
}

function closeTab(tab: MessageTab) {
  const wasActive = tab.key === activeKey.value;
  const result = closeMessageTab(tabs.value, tab.key);
  tabs.value = result.tabs;
  if (!wasActive) return;

  const nextTab = tabs.value.find((item) => item.key === result.nextActiveKey);
  if (nextTab) {
    activeKey.value = nextTab.key;
    void router.replace({ path: '/messages', query: tabRouteQuery(nextTab) });
    return;
  }

  activeKey.value = '';
  void router.replace({
    path: '/messages',
    query: tab.cluster ? { cluster: tab.cluster } : {},
  });
}

function handlePartitionChange(event: { cluster: string; topic: string; partition: string | number }) {
  const key = getMessageTabKey(event.cluster, event.topic);
  tabs.value = tabs.value.map((tab) => tab.key === key ? { ...tab, partition: event.partition } : tab);
}

function handleNavigate(routeParam: { path: string; query?: Record<string, string> }) {
  void router.push({ path: routeParam.path, query: routeParam.query });
}
</script>

<style scoped>
.message-tabs {
  scrollbar-width: thin;
}
</style>
