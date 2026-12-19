import {test} from 'node:test';
import assert from 'node:assert/strict';
import {preview,detectTeams} from '../src/native_server/preview.mjs';

function file(name,data,folder='event/') {
  return Object.assign(new Blob([data]),{name,webkitRelativePath:folder+name});
}

function int64(value) {
  const bytes = Buffer.alloc(8);
  bytes.writeBigInt64LE(BigInt(value));
  return bytes;
}

// Smallest record headers plus full-width entry IDs in control payloads.
function record(id,data) {
  return Buffer.concat([Buffer.from([0,id,data.length,1]),data]);
}
function start(id,name,type) {
  const field = s=>Buffer.concat([Buffer.from([s.length,0,0,0]),Buffer.from(s)]);
  return record(0,Buffer.concat([Buffer.from([0,id,0,0,0]),field(name),field(type),field('')]));
}
function wpilog(...records) {
  return Buffer.concat([Buffer.from('WPILOG\0\x01\0\0\0\0'),...records]);
}

test('WPILog reports team and valid epoch from the prefix, independent of filename',async()=>{
  const data = wpilog(
    start(1,'/SystemStats/TeamNumber','int64'),record(1,int64(2713)),
    start(2,'/SystemStats/SystemTimeValid','boolean'),record(2,Buffer.of(1)),
    start(3,'/SystemStats/EpochTimeMicros','int64'),record(3,int64(Date.UTC(2026,2,15)*1000)),
  );
  const info = await preview(file('akit_24-03-09_marea_q1.WPILOG',data));
  assert.equal(info.team,2713);
  assert.equal(info.season,2026);
});

test('ignore invalid clock, finished entries and a truncated tail, fall back to dated name',async()=>{
  const data = wpilog(
    start(1,'/SystemStats/TeamNumber','int64'),record(0,Buffer.of(1,1,0,0,0)),record(1,int64(999)),
    start(2,'/SystemStats/SystemTimeValid','boolean'),record(2,Buffer.of(0)),
    start(3,'/SystemStats/EpochTimeMicros','int64'),record(3,int64(Date.UTC(2026,2,15)*1000)),
    Buffer.of(0,0,255,0,0)
  );
  const info = await preview(file('Log_24-03-09_16-17-52_q30.wpilog',data));
  assert.equal(info.team,undefined);
  assert.equal(info.season,2024);
  assert.equal((await preview(file('Log_24-02-31.wpilog',data))).season,undefined);
});

test('preview reads bounded prefixes and never treats an FPGA timestamp as the year',async()=>{
  for (const [name,limit] of [['small.wpilog',65536],['small.hoot',80]]) {
    let bytes;
    const info = await preview({name,slice(start,end) {
      assert.equal(start,0);
      bytes = end;
      return new Blob([wpilog(record(1,int64(Date.now())))]);
    }});
    assert.equal(bytes,limit);
    assert.equal(info.team,undefined);
    assert.equal(info.season,undefined);
  }
});

test('Hoot uses its header and only borrows a team for an unambiguous match',async()=>{
  const hoot = Buffer.alloc(80);
  hoot.set([19,1],70);
  hoot.set(int64(Date.UTC(2026,2,15)/1000),72);
  const item = async f=>({hint:await preview(f)});
  const robot = (team,folder)=>item(file('akit_26-03-15_marea_e15.wpilog',wpilog(
    start(12,'/SystemStats/TeamNumber','int64'),record(12,int64(team))
  ),folder));
  const bus = await item(file('MAREA_E15_rio.hoot',hoot));
  const old = await item(file('MAREA_E15_rio_2024-03-15.hoot',new Uint8Array(80)));
  const other = await item(file('MAREA_E16_rio.hoot',hoot));
  const queue = [bus,old,other,await robot(2713),await robot(999,'other/')];
  detectTeams(queue);
  assert.deepEqual(bus.detected,{team:2713,season:2026});
  assert.deepEqual(old.detected,{team:undefined,season:2024});
  assert.equal(other.detected.team,undefined);
  detectTeams([...queue,await robot(999)]);
  assert.equal(bus.detected.team,null);
  detectTeams([bus]);
  assert.equal(bus.detected.team,undefined);
});
