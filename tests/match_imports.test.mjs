import {test} from 'node:test';
import assert from 'node:assert/strict';
import {importMatches} from '../src/web/match_imports.mjs';

function batch(outcomes,overrides={}) {
  const calls = [], delays = [], messages = [];
  const result = importMatches(Object.keys(outcomes),{
    video:true,signal:new AbortController().signal,
    progress:text=>messages.push(text),
    wait:seconds=>delays.push(seconds),
    pull:key=>{
      calls.push(key);
      const status = outcomes[key].shift();
      assert.ok(status,'unexpected attempt for '+key);
      if (typeof status==='number') throw Object.assign(Error('failure '+status),{status});
      return {status};
    },
    ...overrides
  });
  return {calls,delays,messages,result};
}

test('temporary failures back off, then get one final attempt after the batch',async()=>{
  const {calls,delays,messages,result} = batch({
    a:[429,502,503,504,'imported'],b:['imported'],c:[502,'unchanged']
  });
  const r = await result;
  assert.deepEqual(calls,['a','a','a','a','b','c','c','a']);
  assert.deepEqual(delays.slice(0,3),[5,15,45]);
  assert.equal(delays.length,7);
  for (const i of [3,4,6]) assert.ok(delays[i]>=2 && delays[i]<=5);
  assert.equal(delays[5],5);
  assert.ok(messages.some(text=>text.includes('Retrying in 45 seconds')));
  assert.deepEqual([r.imported,r.existing,r.failed.size,r.remaining],[2,1,0,0]);
});

test('permanent errors stay out of retries and the final result replaces the earlier failure',async()=>{
  const {calls,result} = batch({
    a:[404],b:[400],c:[422],d:[424,404],e:[502,502,502,502,429]
  });
  const r = await result;
  assert.deepEqual(calls,['a','b','c','d','e','e','e','e','d','e']);
  assert.deepEqual([...r.failed],[['b','failure 400'],['c','failure 422'],['e','failure 429']]);
  assert.deepEqual([...r.unavailable],[['a','failure 404'],['d','failure 404']]);
  assert.equal(r.remaining,0);
});

test('stop interrupts a real backoff timer and skips all further requests',async()=>{
  const controller = new AbortController();
  const {calls,result} = batch({a:[429],b:['imported']},{
    signal:controller.signal,wait:undefined,
    progress:text=>{ if (text.includes('Retrying in')) queueMicrotask(()=>controller.abort()); }
  });
  const r = await result;
  assert.deepEqual(calls,['a']);
  assert.equal(r.failed.get('a'),'failure 429');
  assert.equal(r.remaining,1);
});

test('stop during pacing leaves the next match unchecked',async()=>{
  const controller = new AbortController();
  const {calls,result} = batch({a:['imported'],b:['imported']},{
    signal:controller.signal,wait:()=>controller.abort()
  });
  const r = await result;
  assert.deepEqual(calls,['a']);
  assert.deepEqual([r.imported,r.remaining],[1,1]);
});

test('server setup failures stop the batch and keep the previous import count',async()=>{
  const {calls,result} = batch({a:['imported'],b:[500],c:['imported']});
  await assert.rejects(result,/1 imported. failure 500/);
  assert.deepEqual(calls,['a','b']);
});

test('scouting continues without video pacing or retries',async()=>{
  const {calls,delays,result} = batch({a:[503],b:['imported'],c:[404]},{video:false});
  const r = await result;
  assert.deepEqual(calls,['a','b','c']);
  assert.deepEqual(delays,[]);
  assert.deepEqual([r.imported,r.failed.size,r.unavailable.size],[1,1,1]);
});
