import assert from 'node:assert/strict';
import { before, test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { build } from 'esbuild';

const filterEntry = fileURLToPath(new URL('../src/utils/message-filter.ts', import.meta.url));
let filterMessagesByKeyword;

before(async () => {
  const result = await build({
    entryPoints: [filterEntry],
    bundle: true,
    format: 'esm',
    platform: 'node',
    write: false,
  });
  const source = result.outputFiles[0].text;
  const url = `data:text/javascript;base64,${Buffer.from(source).toString('base64')}`;
  ({ filterMessagesByKeyword } = await import(url));
});

const messages = [
  { uid: '0-0', k: 'Order-Created', v: '{"status":"pending"}' },
  { uid: '0-1', k: 'order-paid', v: '{"status":"CREATED"}' },
  { uid: '0-2', k: null, v: null },
];

test('blank keywords keep all loaded messages and preserve the array reference', () => {
  assert.equal(filterMessagesByKeyword(messages, '', 'all'), messages);
  assert.equal(filterMessagesByKeyword(messages, '   ', 'key'), messages);
});

test('all scope filters key and value case-insensitively', () => {
  assert.deepEqual(
    filterMessagesByKeyword(messages, '  created  ', 'all').map((message) => message.uid),
    ['0-0', '0-1'],
  );
});

test('key and value scopes only inspect the selected field', () => {
  assert.deepEqual(
    filterMessagesByKeyword(messages, 'created', 'key').map((message) => message.uid),
    ['0-0'],
  );
  assert.deepEqual(
    filterMessagesByKeyword(messages, 'created', 'value').map((message) => message.uid),
    ['0-1'],
  );
});

test('null fields and unmatched keywords produce no false positives', () => {
  assert.deepEqual(filterMessagesByKeyword(messages, 'missing', 'all'), []);
  assert.deepEqual(filterMessagesByKeyword([messages[2]], 'anything', 'all'), []);
});
