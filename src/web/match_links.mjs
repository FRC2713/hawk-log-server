// Plain text for how each log relates to its scouting match.

export function matchName(key) {
  const [,kind,a,b] = key.match(/_(qm|sf|f)(\d+)(?:m(\d+))?$/) || [];
  if (kind==='qm') return 'Qualification '+a;
  if (kind==='sf') return 'Playoff match '+a;
  return kind==='f' ? 'Final '+b : key;
}

function elapsed(us) {
  const minutes = Math.round(Math.abs(us)/6e7);
  const [n,unit] = minutes<120 ? [minutes,'minute'] : minutes<2880 ? [Math.round(minutes/60),'hour'] :
    [Math.round(minutes/1440),'day'];
  return n.toLocaleString()+' '+unit+(n===1?'':'s');
}

// A replay keeps its match number, and the scouting data covers only the last play.
export function isEarlierPlay(link,links) {
  return link.problem==='time_differs' && !link.match_key && link.wall_delta_us<0 &&
    links.some(other=>other.match_key===link.numbered_key);
}

export function problemText(link,team) {
  const named = link.numbered_key && matchName(link.numbered_key);
  switch (link.problem) {
  case 'timer_speed_differ':
    return 'Log and video times may be off by '+(Math.abs(link.speed_difference_us)/1e6).toFixed(1)+
      ' s. Compare a visible moment before using them together.';
  case 'speed_mismatch':
    return "Robot movement in this log doesn't match the video. Check the event and match number.";
  case 'time_differs':
    return 'This log was recorded '+elapsed(link.wall_delta_us)+(link.wall_delta_us<0?' before ':' after ')+
      named+'. Check the match number.';
  case 'team_missing':
    return 'Team '+team+" isn't listed in "+named+'. Check the robot and match number.';
  case 'several_matches':
    return 'More than one match fits this log. Set the match number in Edit session.';
  case 'video_cuts':
    return "This match video has cuts, so log times can't be matched to it. Pull the match again to check for a newer version.";
  case 'no_offset':
    return "Couldn't match log times to this video. Compare them by hand.";
  case 'unconfirmed':
    return "This log has no clock, so its match couldn't be confirmed. Check the match number.";
  }
  return '';
}

export function linkText(link,links) {
  if (isEarlierPlay(link,links)) {
    return 'Earlier play of '+matchName(link.numbered_key)+'. Scouting data covers the replay.';
  }
  if (!link.match_key) return '';
  const method = {timer:'match timer',speed:'robot speed',enable_edges:'enable time'}[link.method];
  return matchName(link.match_key)+(method ? ' · Matched by '+method+' · within '+link.error_us/1e6+' s' : '');
}
