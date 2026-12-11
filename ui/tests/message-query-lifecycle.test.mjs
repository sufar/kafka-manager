import assert from 'node:assert/strict';
import { before, test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { build } from 'esbuild';

const lifecycleEntry = fileURLToPath(new URL('../src/utils/message-query-lifecycle.ts', import.meta.url));
let runMessageQueryMount;

before(async () => {
  const result = await build({
    entryPoints: [lifecycleEntry],
    bundle: true,
    format: 'esm',
    platform: 'node',
    write: false,
  });
  const source = result.outputFiles[0].text;
  const url = `data:text/javascript;base64,${Buffer.from(source).toString('base64')}`;
  ({ runMessageQueryMount } = await import(url));
});

function deferred() {
  let resolve;
  const promise = new Promise((resolvePromise) => {
    resolve = resolvePromise;
  });
  return { promise, resolve };
}

function mountSteps(calls, overrides = {}) {
  return {
    loadSettings: async () => {
      calls.push('settings');
    },
    initializeInputs: () => {
      calls.push('inputs');
      return true;
    },
    loadPartitions: async () => {
      calls.push('partitions');
    },
    recordHistory: () => {
      calls.push('history');
    },
    queryMessages: async () => {
      calls.push('query');
    },
    addGlobalListeners: () => {
      calls.push('listeners');
    },
    ...overrides,
  };
}

test('runs the complete mount sequence while the component is alive', async () => {
  const calls = [];
  await runMessageQueryMount(() => false, mountSteps(calls));
  assert.deepEqual(calls, ['settings', 'inputs', 'partitions', 'history', 'query', 'listeners']);
});

test('closing during settings loading prevents input initialization and every later step', async () => {
  const calls = [];
  const settings = deferred();
  let disposed = false;
  const mounting = runMessageQueryMount(
    () => disposed,
    mountSteps(calls, {
      loadSettings: async () => {
        calls.push('settings');
        await settings.promise;
      },
    }),
  );

  disposed = true;
  settings.resolve();
  await mounting;
  assert.deepEqual(calls, ['settings']);
});

test('closing during partition loading prevents history, query and global listeners', async () => {
  const calls = [];
  const partitions = deferred();
  let disposed = false;
  const mounting = runMessageQueryMount(
    () => disposed,
    mountSteps(calls, {
      loadPartitions: async () => {
        calls.push('partitions');
        await partitions.promise;
      },
    }),
  );

  await Promise.resolve();
  await Promise.resolve();
  disposed = true;
  partitions.resolve();
  await mounting;
  assert.deepEqual(calls, ['settings', 'inputs', 'partitions']);
});

test('closing during the initial query prevents global listener registration', async () => {
  const calls = [];
  const query = deferred();
  let disposed = false;
  const mounting = runMessageQueryMount(
    () => disposed,
    mountSteps(calls, {
      queryMessages: async () => {
        calls.push('query');
        await query.promise;
      },
    }),
  );

  await Promise.resolve();
  await Promise.resolve();
  await Promise.resolve();
  disposed = true;
  query.resolve();
  await mounting;
  assert.deepEqual(calls, ['settings', 'inputs', 'partitions', 'history', 'query']);
});

test('a mount without a topic only initializes inputs and listeners', async () => {
  const calls = [];
  await runMessageQueryMount(
    () => false,
    mountSteps(calls, {
      initializeInputs: () => {
        calls.push('inputs');
        return false;
      },
    }),
  );
  assert.deepEqual(calls, ['settings', 'inputs', 'listeners']);
});
