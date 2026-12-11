export interface MessageTab {
  key: string;
  cluster: string;
  topic: string;
  partition: string | number;
}

export function getMessageTabKey(cluster: string, topic: string): string {
  return JSON.stringify([cluster, topic]);
}

export function normalizeMessagePartition(value: unknown): string | number {
  if (typeof value === 'number') {
    return Number.isInteger(value) && value >= 0 ? value : 'all';
  }
  if (typeof value === 'string' && /^\d+$/.test(value)) {
    return Number(value);
  }
  return 'all';
}

/**
 * Open a new tab or reuse an existing cluster/topic tab.
 * Re-opening an existing tab also applies the newly requested partition.
 */
export function openMessageTab(
  tabs: MessageTab[],
  cluster: string,
  topic: string,
  partition?: unknown,
): { tabs: MessageTab[]; activeKey: string } {
  const activeKey = getMessageTabKey(cluster, topic);
  const nextPartition = normalizeMessagePartition(partition);
  const existing = tabs.find((tab) => tab.key === activeKey);

  if (!existing) {
    return {
      tabs: [...tabs, { key: activeKey, cluster, topic, partition: nextPartition }],
      activeKey,
    };
  }

  if (existing.partition === nextPartition) {
    return { tabs, activeKey };
  }

  return {
    tabs: tabs.map((tab) => tab.key === activeKey ? { ...tab, partition: nextPartition } : tab),
    activeKey,
  };
}

/** Remove a tab and select the right-hand neighbour, falling back to the left. */
export function closeMessageTab(
  tabs: MessageTab[],
  key: string,
): { tabs: MessageTab[]; nextActiveKey: string | null } {
  const index = tabs.findIndex((tab) => tab.key === key);
  if (index === -1) {
    return { tabs, nextActiveKey: null };
  }

  const nextTabs = tabs.filter((tab) => tab.key !== key);
  return {
    tabs: nextTabs,
    nextActiveKey: nextTabs[Math.min(index, nextTabs.length - 1)]?.key ?? null,
  };
}
