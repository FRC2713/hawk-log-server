// Preview only. The server still decodes the original and verifies session timing.
const decoder = new TextDecoder();

function clockYear(ms) {
  const year = new Date(ms).getUTCFullYear();
  if (year>=1992 && year<=2100) return year;
}

function filenameYear(name) {
  const match = name.match(/(?:^|_)(\d{2}|\d{4})(-\d\d-\d\d)(?=_|\.)/);
  if (!match) return;
  const date = match[1].padStart(4,'20')+match[2];
  const ms = Date.parse(date);
  if (Number.isFinite(ms) && new Date(ms).toISOString().startsWith(date)) return clockYear(ms);
}

function wpilog(view) {
  const bytes = new Uint8Array(view.buffer);
  const u32 = at => view.getUint32(at,true);
  const text = (at,n) => decoder.decode(bytes.subarray(at,at+n));
  if (bytes.length<12 || text(0,6)!=='WPILOG' || bytes[7]!==1) return {};

  // Entries have variable-width headers. Ignore any record cut by the preview limit.
  const fields = new Map();
  let team, season, valid;
  let pos = 12+u32(8);
  function read(n) {
    let value = 0;
    for (let i=0;i<n;i++) value += bytes[pos++] * 256**i;
    return value;
  }
  while (pos<bytes.length) {
    const header = bytes[pos++];
    const idWidth = 1+(header&3), sizeWidth = 1+((header>>2)&3), timeWidth = 1+((header>>4)&7);
    if (pos+idWidth+sizeWidth+timeWidth>bytes.length) break;
    const id = read(idWidth), size = read(sizeWidth);
    pos += timeWidth;
    const end = pos+size;
    if (end>bytes.length) break;
    if (id===0 && size>=5 && bytes[pos]<=1) {
      const entry = u32(pos+1);
      fields.delete(entry); // Finish or reuse of an entry ID.
      if (bytes[pos]===0 && size>=13) {
        const length = u32(pos+5), type = pos+9+length;
        if (type+4<=end && type+4+u32(type)<=end) {
          const name = text(pos+9,length).replace(/^\//,'');
          const kind = text(type+4,u32(type));
          if (kind==='int64' && name==='SystemStats/TeamNumber') fields.set(entry,'team');
          if (kind==='boolean' && name==='SystemStats/SystemTimeValid') fields.set(entry,'valid');
          if (kind==='int64' && /^(SystemStats\/)?(EpochTimeMicros|SystemTime|UnixTime)$/i.test(name)) fields.set(entry,'time');
        }
      }
    } else if (fields.has(id)) {
      const field = fields.get(id);
      if (field==='valid' && size===1) valid = !!bytes[pos];
      if (size===8) {
        const n = Number(view.getBigInt64(pos,true));
        if (field==='team' && n>0 && n<=2147483647) team = n;
        if (field==='time') {
          const ms = n>=1e17 ? n/1e6 : n>=1e14 ? n/1000 : n>=1e11 ? n : n*1000;
          season = clockYear(ms);
        }
      }
    }
    if (team && season && valid) break;
    pos = end;
  }
  return {team,season:valid===false ? undefined : season};
}

export async function preview(file) {
  const hoot = /\.hoot$/i.test(file.name);
  const view = new DataView(await file.slice(0,hoot ? 80 : 64*1024).arrayBuffer());
  const info = hoot ? {} : wpilog(view);
  if (hoot && view.byteLength===80 && view.getUint8(70)===19 && view.getUint8(71)===1) {
    info.season = clockYear(Number(view.getBigUint64(72,true))*1000);
  }
  info.season ??= filenameYear(file.name);
  const match = file.name.match(/(?:^|_)([a-z0-9-]*[a-z][a-z0-9-]*)_((?:[qp]m?|ef?|qf|sf|f)\d+)(?=_|\.)/i);
  const folder = file.webkitRelativePath?.slice(0,-file.name.length) || '';
  const key = match && info.season ? JSON.stringify([folder,info.season,match[1].toLowerCase(),match[2].toLowerCase()]) : null;
  return {...info,hoot,key};
}

// Only borrow a team from unambiguous WPILogs for this match in this folder.
// Recompute from the original hints after additions and removals.
export function detectTeams(queue) {
  const teams = new Map();
  for (const {hint:{team,key}} of queue) {
    if (key && team) teams.set(key,teams.has(key) && teams.get(key)!==team ? null : team);
  }
  for (const item of queue) {
    const {hoot,key,team,season} = item.hint;
    item.detected = {team:hoot ? teams.get(key) : team,season};
  }
}
