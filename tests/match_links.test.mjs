import {test} from 'node:test';
import assert from 'node:assert/strict';
import {isEarlierPlay,linkText,matchName,problemText} from '../src/web/match_links.mjs';

const link = values => ({match_key:null,numbered_key:'2026new_f1m1',problem:null,...values});

test('match keys read as match names',()=>{
  assert.equal(matchName('2026new_qm12'),'Qualification 12');
  assert.equal(matchName('2026new_sf13m1'),'Playoff match 13');
  assert.equal(matchName('2026new_f1m2'),'Final 2');
});

test('each problem says what happened and what to check',()=>{
  const text = (problem,values) => problemText(link({problem,...values}),2713);
  assert.equal(text('timer_speed_differ',{speed_difference_us:-1_200_000}),
    'Log and video times may be off by 1.2 s. Compare a visible moment before using them together.');
  assert.equal(text('time_differs',{wall_delta_us:-2_500_000_000}),
    'This log was recorded 42 minutes before Final 1. Check the match number.');
  assert.equal(text('time_differs',{wall_delta_us:180_000_000_000}),
    'This log was recorded 2 days after Final 1. Check the match number.');
  assert.equal(text('team_missing'),"Team 2713 isn't listed in Final 1. Check the robot and match number.");
  for (const problem of ['speed_mismatch','several_matches','video_cuts','no_offset','unconfirmed']) {
    assert.match(text(problem),/\.$/);
  }
  assert.equal(problemText(link(),2713),'');
});

test('the first play of a replayed match is not a problem',()=>{
  const first = link({problem:'time_differs',wall_delta_us:-2_500_000_000});
  const replay = link({match_key:'2026new_f1m1',method:'timer',error_us:200_000});
  assert.equal(isEarlierPlay(first,[first]),false);
  assert.equal(isEarlierPlay(first,[first,replay]),true);
  assert.equal(linkText(first,[first,replay]),'Earlier play of Final 1. Scouting data covers the replay.');
  assert.equal(linkText(replay,[first,replay]),'Final 1 · Matched by match timer · within 0.2 s');
  assert.equal(linkText(link(),[]),'');
});
