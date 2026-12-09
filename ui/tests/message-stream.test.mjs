import assert from 'node:assert/strict';
import { before, beforeEach, test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { build } from 'esbuild';

const clientEntry = fileURLToPath(new URL('../src/api/client.ts', import.meta.url));
const tauriMock = fileURLToPath(new URL('./fixtures/tauri-core-mock.mjs', import.meta.url));
let apiClient;

before(async () => {
  const result = await build({
    entryPoints: [clientEntry],
    bundle: true,
    format: 'esm',
    platform: 'node',
    write: false,
    plugins: [{
      name: 'tauri-core-mock',
      setup(build) {
        build.onResolve({ filter: /^@tauri-apps\/api\/core$/ }, () => ({ path: tauriMock }));
      },
    }],
  });
  const source = result.outputFiles[0].text;
  const url = `data:text/javascript;base64,${Buffer.from(source).toString('base64')}`;
  ({ apiClient } = await import(url));
});

beforeEach(() => {
  globalThis.__messageStreamTauriMock = {
    channels: [],
    invoke: async (command) => {
      if (command === 'message_list_stream' || command === 'cancel_message_list') return;
      throw new Error(`Unexpected command in message stream test: ${command}`);
    },
  };
});

function messages(count, firstOffset = 0) {
  return Array.from({ length: count }, (_, index) => ({
    partition: 0,
    offset: firstOffset + index,
    value: `message-${firstOffset + index}`,
  }));
}

function recordStream() {
  const batches = [];
  const completions = [];
  const errors = [];
  apiClient.getMessagesStream('cluster', 'topic', { max_messages: 100 }, {
    onBatch: (batch) => batches.push(batch),
    onComplete: (data) => completions.push(data),
    onError: (error) => errors.push(error),
  });
  const channel = globalThis.__messageStreamTauriMock.channels.at(-1);
  assert.ok(channel, 'getMessagesStream must create a Tauri Channel');
  return { batches, completions, errors, channel };
}

async function flushInvokePromise() {
  await new Promise((resolve) => setTimeout(resolve, 0));
}

function sendBatch(channel, batch, progress, total = 120) {
  channel.onmessage({
    event: 'batch',
    data: { messages: batch, progress, total },
  });
}

function sendComplete(channel, actualTotal) {
  channel.onmessage({
    event: 'complete',
    data: {
      actual_total: actualTotal,
      browse: {
        page_complete: true,
        complete: false,
        has_more: true,
        next_cursor: { version: 1 },
        made_progress: true,
        partitions_completed: 0,
        partitions_total: 1,
        stop_reason: 'page_complete',
        retention_truncated: false,
        elapsed_ms: 1,
      },
    },
  });
}

test('does not synthesize completion when invoke resolves before the trailing 20 of 120 messages', async () => {
  const { batches, completions, errors, channel } = recordStream();

  // The first large batch has arrived; Rust finishes before the trailing Channel fetch callbacks run.
  sendBatch(channel, messages(100), 100);
  await flushInvokePromise();

  assert.equal(completions.length, 0, 'invoke resolution is not a stream terminal event');

  sendBatch(channel, messages(20, 100), 120);
  sendComplete(channel, 120);

  assert.deepEqual(batches.map((batch) => batch.length), [100, 20]);
  assert.equal(completions.length, 1);
  assert.equal(completions[0].actual_total, 120);
  assert.equal(completions[0].browse.stop_reason, 'page_complete');
  assert.deepEqual(errors, []);
});

test('keeps a 90-message tail batch when invoke resolves before any Channel callback', async () => {
  const { batches, completions, errors, channel } = recordStream();

  await flushInvokePromise();
  assert.equal(completions.length, 0, 'an early invoke resolution must not close the page');

  sendBatch(channel, messages(90), 90, 90);
  sendComplete(channel, 90);

  assert.deepEqual(batches.map((batch) => batch.length), [90]);
  assert.equal(completions.length, 1);
  assert.equal(completions[0].actual_total, 90);
  assert.deepEqual(errors, []);
});
