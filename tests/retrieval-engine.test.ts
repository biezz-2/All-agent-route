import test from 'node:test';
import assert from 'node:assert/strict';
import {
  HybridRetrievalEngine,
  SearchableItem,
} from '../src/retrieval/engine.js';

function tool(id: string, name: string, server: string, compact: string, tier = 0): SearchableItem {
  return {
    id: `${server}::${id}`,
    name,
    server_id: server,
    description: `${name} tool for ${server}`,
    compact,
    tier,
  };
}

const FIXTURE: SearchableItem[] = [
  tool('push', 'push_code', 'git', 'git push commit branch remote to origin', 1),
  tool('pull', 'pull_code', 'git', 'git pull fetch merge remote changes', 0),
  tool('read', 'read_file', 'fs', 'read file text path contents from disk', 0),
];

test('Retrieval: BM25 search returns ranked results', () => {
  const engine = new HybridRetrievalEngine();
  engine.indexTools(FIXTURE);
  const res = engine.search('git push commit', 5);
  assert.ok(res.length > 0);
  assert.equal(res[0].id, 'git::push');
  assert.ok(res[0].score > 0);
});

test('Retrieval: empty/blank query returns []', () => {
  const engine = new HybridRetrievalEngine();
  engine.indexTools(FIXTURE);
  assert.deepEqual(engine.search(''), []);
  assert.deepEqual(engine.search('   '), []);
});

test('Retrieval: addTool upserts — re-adding same id does not duplicate', () => {
  const engine = new HybridRetrievalEngine();
  engine.indexTools([FIXTURE[0]]);

  const updated = { ...FIXTURE[0], name: 'push_code_v2', compact: 'git push force commit' };
  engine.addTool(updated);
  engine.addTool(updated); // second add must still be a single doc

  const res = engine.search('git push commit', 10);
  const matches = res.filter((r) => r.id === 'git::push');
  assert.equal(matches.length, 1, 'addTool must upsert, not duplicate');
  assert.equal(matches[0].name, 'push_code_v2');
});

test('Retrieval: stale index id (missing itemsMap entry) is skipped, not crashed', () => {
  const engine = new HybridRetrievalEngine();
  engine.indexTools(FIXTURE);
  // Simulate index/map drift: index a doc directly in MiniSearch without
  // registering it in itemsMap.
  const ghost: SearchableItem = {
    id: 'ghost::phantom',
    name: 'phantom git push tool',
    server_id: 'ghost',
    description: 'phantom git push commit',
    compact: 'git push commit phantom',
    tier: 0,
  };
  (engine as unknown as { miniSearch: { add(d: SearchableItem): void } }).miniSearch.add(ghost);

  const res = engine.search('git push commit', 10);
  assert.ok(res.every((r) => r.id !== 'ghost::phantom'));
  assert.ok(res.some((r) => r.id === 'git::push'));
});

test('Retrieval: default relevance floor drops weak tail matches', () => {
  const engine = new HybridRetrievalEngine();
  engine.indexTools(FIXTURE);
  const res = engine.search('git push commit', 5);
  // 'git pull' is a weak lexical match relative to the strong 'push' hit and
  // must be filtered by the default conservative floor.
  assert.ok(
    res.every((r) => r.id !== 'git::pull'),
    `weak tail match should be floored out, got: ${JSON.stringify(res.map((r) => r.id))}`
  );
});

test('Retrieval: minScoreRatio=0 disables the relative floor', () => {
  const engine = new HybridRetrievalEngine({ minScoreRatio: 0, minScore: 0 });
  engine.indexTools(FIXTURE);
  const res = engine.search('git push commit', 5);
  assert.ok(res.some((r) => r.id === 'git::pull'), 'floor disabled → weak match kept');
});

test('Retrieval: absolute minScore floor drops low-scoring results', () => {
  const engine = new HybridRetrievalEngine({ minScore: 1000, minScoreRatio: 0 });
  engine.indexTools(FIXTURE);
  const res = engine.search('git push commit', 5);
  assert.deepEqual(res, [], 'absurd minScore should filter everything');
});
