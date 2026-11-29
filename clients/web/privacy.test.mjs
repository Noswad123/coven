import {test} from 'node:test';
import assert from 'node:assert/strict';
import {initialState, receiveFleet, failFleet, expireFleet, invalidateProfiled, projectFleet, projectSessions, validateFleet} from './app.js';

const now = 100000;
const marker = {profile: 'directory_inventory_v1', policy_id: 'a'.repeat(64), gateway_generation: 'b'.repeat(64)};
const row = {id: 'c'.repeat(64), title: 'OUTSIDE_CANARY', project: '/OUTSIDE_CANARY', pane_name: 'OUTSIDE_LABEL',
  provider: 'djinn', activity: 'working', evidence: 'kitsune_snapshot', provider_candidates: ['djinn'],
  observed_at_ms: now, output_available: false, privacy: {class: 'confirmed_outside', reason: 'outside'}};
const fleet = () => ({contract: 'coven.fleet-observer.v1', generated_at_ms: now, refresh_interval_ms: 3000, stale_after_ms: 15000,
  endpoints: [{id: 'work', label: 'Work', connection: 'reachable', observed_at_ms: now, last_attempt_at_ms: now,
    error: null, privacy: {...marker}, agents: [{...row, privacy: {...row.privacy}, provider_candidates: [...row.provider_candidates]}]}]});

test('profile failures and serving expiry discard retained row objects, ordinary stale rows remain', () => {
  const value = fleet(); const ordinary = {...value.endpoints[0], id: 'ordinary', agents: [{...row, id: 'd'.repeat(64)}]};
  delete ordinary.privacy; delete ordinary.agents[0].privacy; value.endpoints.push(ordinary);
  const state = receiveFleet(initialState(), value, now);
  for (const invalidated of [failFleet(state), expireFleet(state, now + 15000), invalidateProfiled(state)]) {
    assert.equal(invalidated.snapshot.endpoints[0].agents.length, 0);
    assert.equal(invalidated.snapshot.endpoints[1].agents.length, 1);
    assert.equal(projectFleet(invalidated, '', now + 15000).cards.length, 1);
    assert.ok(!JSON.stringify(invalidated.snapshot.endpoints[0]).includes('OUTSIDE_CANARY'));
  }
});

test('request revision rejects delayed responses after invalidation or newer classification', () => {
  let state = receiveFleet(initialState(), fleet(), now);
  const ticket = state.revision;
  state = invalidateProfiled(state);
  assert.equal(receiveFleet(state, fleet(), now, ticket), state);
  const restricted = fleet(); restricted.endpoints[0].agents = [{...row, id: 'f'.repeat(64), title: 'Session cccccccccccc',
    project: '', pane_name: null, activity: 'unknown', privacy: {class: 'restricted_tree', reason: 'inside_root'}}];
  const currentTicket = state.revision;
  state = receiveFleet(state, restricted, now, currentTicket);
  assert.equal(state.failed, false);
  assert.equal(receiveFleet(state, fleet(), now, currentTicket), state);
  assert.ok(!JSON.stringify(state.snapshot).includes('OUTSIDE_CANARY'));
});

test('established marker cannot disappear, mismatch, or return from a retired gateway generation', () => {
  const state = receiveFleet(initialState(), fleet(), now);
  for (const change of ['missing', 'policy', 'profile', 'generation', 'endpoint']) {
    const value = fleet();
    if (change === 'missing') delete value.endpoints[0].privacy;
    if (change === 'endpoint') value.endpoints = [];
    if (change === 'policy') value.endpoints[0].privacy.policy_id = 'e'.repeat(64);
    if (change === 'profile') value.endpoints[0].privacy.profile = 'future';
    if (change === 'generation') value.endpoints[0].privacy.gateway_generation = null;
    const failed = receiveFleet(state, value, now);
    assert.equal(failed.failed, true, change);
    assert.equal(failed.snapshot.endpoints[0].agents.length, 0);
    assert.equal(receiveFleet(failed, value, now).failed, true, change);
  }
  const fresh = fleet(); fresh.endpoints[0].privacy.gateway_generation = 'e'.repeat(64);
  const restarted = receiveFleet(state, fresh, now);
  assert.equal(restarted.failed, false);
  assert.equal(receiveFleet(restarted, fleet(), now).failed, true);
});

test('closed privacy classes, reasons and endpoint output refusal are validated', () => {
  for (const change of ['class', 'reason', 'extra', 'missing', 'output']) {
    const value = fleet(); const agent = value.endpoints[0].agents[0];
    if (change === 'class') agent.privacy = {class: 'future', reason: 'outside'};
    if (change === 'reason') agent.privacy = {class: 'confirmed_outside', reason: 'inside_root'};
    if (change === 'extra') agent.privacy.extra = 'CANARY';
    if (change === 'missing') delete agent.privacy;
    if (change === 'output') agent.output_available = true;
    assert.throws(() => validateFleet(value), change);
  }
});

test('prototype-like endpoint IDs cannot erase established privacy fences', () => {
  for (const id of ['__proto__', 'constructor', 'toString']) {
    const value = fleet(); value.endpoints[0].id = id;
    const state = receiveFleet(initialState(), value, now);
    assert.equal(state.failed, false);
    const downgrade = fleet(); downgrade.endpoints[0].id = id;
    delete downgrade.endpoints[0].privacy; delete downgrade.endpoints[0].agents[0].privacy;
    const failed = receiveFleet(state, downgrade, now);
    assert.equal(failed.failed, true);
    assert.equal(failed.snapshot.endpoints[0].agents.length, 0);
  }
});

test('profiled cards cannot join native conversation metadata', () => {
  const state = receiveFleet(initialState(), fleet(), now);
  const target = {id: 'f'.repeat(64), association_status: 'verified',
    card: {fleet_endpoint_id: 'work', fleet_agent_id: row.id, binding_id: 'e'.repeat(64)}};
  assert.equal(projectSessions(state, [target], '', '', now)[0].target, null);
});
