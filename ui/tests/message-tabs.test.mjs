import assert from 'node:assert/strict';
import { before, test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { build } from 'esbuild';

const tabsEntry = fileURLToPath(new URL('../src/utils/message-tabs.ts', import.meta.url));
let closeMessageTab;
let getMessageTabKey;
let normalizeMessagePartition;
let openMessageTab;

before(async () => {
  const result = await build({
    entryPoints: [tabsEntry],
    bundle: true,
    format: 'esm',
    platform: 'node',
    write: false,
  });
  const source = result.outputFiles[0].text;
  const url = `data:text/javascript;base64,${Buffer.from(source).toString('base64')}`;
  ({ closeMessageTab, getMessageTabKey, normalizeMessagePartition, openMessageTab } = await import(url));
});

test('opening a topic creates a tab named by that topic', () => {
  const result = openMessageTab([], 'cluster-a', 'orders');
  assert.equal(result.tabs.length, 1);
  assert.deepEqual(result.tabs[0], {
    key: getMessageTabKey('cluster-a', 'orders'),
    cluster: 'cluster-a',
    topic: 'orders',
    partition: 'all',
  });
  assert.equal(result.activeKey, result.tabs[0].key);
});

test('re-opening the same cluster/topic reuses its tab and applies a requested partition', () => {
  const first = openMessageTab([], 'cluster-a', 'orders');
  const same = openMessageTab(first.tabs, 'cluster-a', 'orders');
  assert.equal(same.tabs, first.tabs);
  assert.equal(same.tabs.length, 1);

  const partitioned = openMessageTab(same.tabs, 'cluster-a', 'orders', '3');
  assert.equal(partitioned.tabs.length, 1);
  assert.equal(partitioned.tabs[0].partition, 3);
  assert.equal(partitioned.activeKey, first.activeKey);
});

test('same-named topics in different clusters have independent tabs', () => {
  const first = openMessageTab([], 'cluster-a', 'orders');
  const second = openMessageTab(first.tabs, 'cluster-b', 'orders');
  assert.equal(second.tabs.length, 2);
  assert.notEqual(second.tabs[0].key, second.tabs[1].key);
  assert.equal(second.activeKey, second.tabs[1].key);
});

test('closing the active tab selects the right neighbour, then the left neighbour', () => {
  const a = openMessageTab([], 'cluster-a', 'a');
  const b = openMessageTab(a.tabs, 'cluster-a', 'b');
  const c = openMessageTab(b.tabs, 'cluster-a', 'c');

  const closeMiddle = closeMessageTab(c.tabs, b.activeKey);
  assert.deepEqual(closeMiddle.tabs.map((tab) => tab.topic), ['a', 'c']);
  assert.equal(closeMiddle.nextActiveKey, c.activeKey);

  const closeLast = closeMessageTab(closeMiddle.tabs, c.activeKey);
  assert.equal(closeLast.nextActiveKey, a.activeKey);
  assert.deepEqual(closeLast.tabs.map((tab) => tab.topic), ['a']);

  const closeOnly = closeMessageTab(closeLast.tabs, a.activeKey);
  assert.deepEqual(closeOnly.tabs, []);
  assert.equal(closeOnly.nextActiveKey, null);
});

test('closing an unknown tab and invalid partitions are safe no-ops/defaults', () => {
  const opened = openMessageTab([], 'cluster-a', 'orders');
  assert.equal(closeMessageTab(opened.tabs, 'missing').tabs, opened.tabs);
  assert.equal(normalizeMessagePartition(undefined), 'all');
  assert.equal(normalizeMessagePartition('-1'), 'all');
  assert.equal(normalizeMessagePartition('1.5'), 'all');
  assert.equal(normalizeMessagePartition('2'), 2);
  assert.equal(normalizeMessagePartition(0), 0);
});
