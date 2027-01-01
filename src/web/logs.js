import {preview,detectTeams} from './preview.mjs';
import {importMatches} from './match_imports.mjs';
import {isEarlierPlay,linkText,matchName,problemText} from './match_links.mjs';

const value = id => el(id).value.trim();
const count = (n, noun) => n.toLocaleString()+' '+noun+(n===1?'':'s');
const order = new Intl.Collator(undefined,{numeric:true,sensitivity:'base'});
let token = '', busy = false;
let entries = [], recordings = {}, sessions = new Map(), robots = new Map(), robotNotes = {}, devices = [];
let queue = [], selected;
let preferDetected = false;
let revision, subset, savedFilters, moveRequest;
let selecting = false;
const checked = new Set();

function node(tag, className, text) {
  const element = document.createElement(tag);
  if (className) element.className = className;
  if (text != null) element.textContent = text;
  return element;
}
function row(cls, ...values) {
  const element = node('div','list '+cls);
  for (const item of values) element.append(item instanceof Node ? item : node('span','',item));
  return element;
}
function button(text, onClick) {
  const element = node('button','flat',text);
  element.type = 'button';
  element.onclick = onClick;
  return element;
}
function message(id,text='',error=false) {
  el(id).textContent = text;
  el(id).classList.toggle('error',error);
}
function table(id, columns, rows) {
  const table = node('table');
  const header = table.createTHead().insertRow();
  for (const column of columns) {
    const th = node('th','',column.name ?? column);
    th.scope = 'col';
    th.title = column.logical_type ?? '';
    header.append(th);
  }
  const body = table.createTBody();
  for (const values of rows) {
    const tr = body.insertRow();
    for (const v of values) tr.insertCell().textContent = typeof v==='string' ? v : JSON.stringify(v);
  }
  el(id).replaceChildren(table);
  el(id).hidden = false;
}

function requestHeaders(type) {
  const headers = {'Content-Type':type};
  if (mode==='local') headers['X-Hawk-Log-Server']='browser';
  if (mode==='bearer') headers.Authorization='Bearer '+token;
  return headers;
}

async function post(path,body='',type='text/plain') {
  const headers = requestHeaders(type);
  const response = await fetch(path,{method:'POST',headers,body,mode:'same-origin'});
  return readResponse(response.status,await response.text(),response.statusText);
}

async function uploadLog(path,file,progress) {
  if (file.size>128*1024*1024) throw Error('Choose a log up to 128 MiB.');
  const type = 'application/octet-stream';
  if (mode==='local') {
    progress('Importing…');
    return post(path,file,type);
  }
  const headers = requestHeaders(type);
  let body = file;
  if (/\.wpilog$/i.test(file.name) && file.size>=1024*1024 && typeof CompressionStream==='function') {
    progress('Compressing…');
    const stream = file.stream().pipeThrough(new CompressionStream('gzip'));
    const compressed = await new Response(stream).blob();
    if (compressed.size<file.size) {
      body = compressed;
      headers['Content-Encoding'] = 'gzip';
    }
  }
  // Fetch does not expose upload progress. Track the bytes sent over the wire.
  progress('Uploading…');
  const response = await new Promise((resolve,reject)=>{
    const xhr = new XMLHttpRequest();
    xhr.open('POST',path);
    for (const [name,value] of Object.entries(headers)) xhr.setRequestHeader(name,value);
    xhr.upload.onprogress = event=>{
      if (event.lengthComputable && event.total) progress('Uploading '+Math.floor(100*event.loaded/event.total)+'%');
    };
    xhr.upload.onload = ()=>progress('Importing…');
    xhr.onerror = ()=>reject(Error('Upload failed. Check your connection and retry.'));
    xhr.onload = ()=>resolve(xhr);
    xhr.send(body);
  });
  return readResponse(response.status,response.responseText,response.statusText);
}

function readResponse(status,text,statusText) {
  if (status===401) {
    if (mode==='local') throw Error('Open the local address printed by the server and reload the page.');
    if (mode==='team') throw Error('Open Tokens to sign in again, then retry.');
    token = '';
    el('details').close();
    el('moveDialog').close();
    route();
    throw Error('Access denied. Check your token and reconnect.');
  }
  if (status<200 || status>=300) throw Object.assign(Error(text || statusText),{status});
  return JSON.parse(text);
}

async function task(work,output='notice',lock='main') {
  if (busy) return;
  busy = true;
  const controls = document.querySelectorAll('header,#metadata,#moveForm,'+lock);
  for (const section of controls) section.inert = true;
  message(output);
  try { await work(); }
  catch (error) {
    message(el(output).closest('[hidden],dialog:not([open])') ? 'notice' : output, error.message,true);
  } finally {
    for (const section of controls) section.inert = false;
    busy = false;
  }
}

function route() {
  if (busy && (el('details').open || el('moveDialog').open)) return;
  el('details').close();
  el('moveDialog').close();
  el('duckdb').close();
  const hash = location.hash.slice(1);
  const loggedOut = mode==='bearer' && !token;
  let page = loggedOut ? 'connect' : ['library','sql'].includes(hash) ? hash : 'import';
  if (!loggedOut && hash.startsWith('session/')) {
    selected = sessions.get(hash.slice(8));
    page = selected ? 'detail' : 'library';
    if (selected) showDetail();
  }
  nav.hidden = loggedOut;
  markPage(page==='detail' ? 'library' : page);
  el('identity').replaceChildren(mode==='local' ? 'Local library' : 'Team server');
  if (mode==='bearer' && !loggedOut) {
    el('identity').replaceChildren(button('Disconnect',()=>location.reload()));
  }
  for (const section of document.querySelectorAll('main > section')) section.hidden = section.id !== page;
  document.title = el(page).querySelector('h1').textContent+' · Hawk Log Server';
  window.scrollTo(0,0);
}

function robotLabel(m) {
  return [m.robot,m.team && 'Team '+m.team,m.season].filter(Boolean).join(' · ');
}
function options(id,items,placeholder) {
  const select = el(id), previous = select.value;
  select.replaceChildren();
  if (placeholder) select.add(new Option(placeholder,''));
  for (const [key,text] of items) select.add(new Option(text,key));
  if (items.has(previous)) select.value = previous;
}
function eventKey(info) {
  return info.event_code || info.event || '';
}
function pullMatch(key,only_missing=false) {
  return post('/api/logs',JSON.stringify({provider:'frcscout',match_key:key,only_missing}),'application/json');
}
async function pullVideo(key) {
  try {
    return await post('/api/videos/pull',JSON.stringify({match_key:key}),'application/json');
  } catch (error) {
    if (error instanceof TypeError) throw Object.assign(Error('Lost connection to the server.'),{status:502});
    throw error;
  }
}
el('scoutMissing').onclick = () => importMissing(false);
el('pullVideos').onclick = () => importMissing(true);
function importMissing(video) {
  return task(()=>runImports(video),'scoutStatus','main > section:not(#import),#upload,#scoutImport');
}
async function runImports(video) {
  const stop = el('stopScouting'), report = el('scoutReport');
  const controller = new AbortController();
  stop.onclick = () => {
    controller.abort();
    stop.disabled = true;
    message('scoutStatus','Stopping after the current request…');
  };
  stop.disabled = false;
  stop.hidden = false;
  el('scoutMissing').hidden = true;
  el('pullVideos').hidden = true;
  report.hidden = true;
  report.open = false;
  report.querySelector('summary').textContent = video?'Matches without video':'Matches without scouting data';
  try {
    message('scoutStatus',video?'Checking saved videos…':'Checking the library and FRC Vision Scout…');
    const {available,unavailable:missing=[],covered,unidentified_sessions} = await post(video?'/api/videos/missing':'/api/scouting/missing');
    available.sort(order.compare);
    const {imported,existing,unavailable,failed,remaining} = await importMatches(available,{
      video,signal:controller.signal,progress:text=>message('scoutStatus',text),
      pull:video?pullVideo:async key=>(await pullMatch(key,true))[0]
    });
    for (const key of missing) unavailable.set(key,'Unavailable on FRC Vision Scout');
    const summary = [imported+' imported',(existing+covered)+' already in the library',unavailable.size+' unavailable'];
    if (failed.size) summary.push(failed.size+' failed');
    if (remaining) summary.push(remaining+' left to check');
    let text = (controller.signal.aborted?'Stopped. ':'')+(video?'Videos · ':'')+summary.join(', ')+'.';
    if (!available.length && !unavailable.size && !covered) text = 'No competition matches identified.';
    if (unidentified_sessions) text += ' Skipped '+count(unidentified_sessions,'session')+' without a recognizable competition match.';
    if (failed.size) text += ' Run the import again to retry failed matches.';
    report.querySelector('div').replaceChildren(
      ...[...failed].map(([key,reason])=>node('p','',key+' — '+reason)),
      ...[...unavailable.keys()].sort(order.compare).map(key=>node('p','',key+' — '+unavailable.get(key)))
    );
    report.hidden = !unavailable.size && !failed.size;
    if (!video && (imported || existing)) await reload();
    message('scoutStatus',text,!!failed.size);
  } finally {
    stop.hidden = true;
    el('scoutMissing').hidden = false;
    el('pullVideos').hidden = false;
  }
}
el('pullVideo').onclick = () => {
  if (el('scoutKey').reportValidity()) importScouting(null,true);
};
function importScouting(file,video=false) {
  task(async () => {
    el('scoutReport').hidden = true;
    let results;
    if (file) {
      message('scoutStatus','Importing '+file.name+'…');
      results = await post('/api/logs?filename='+encodeURIComponent(file.name),file,'application/zip');
    } else {
      let key = value('scoutKey');
      if (URL.canParse(key)) {
        const url = new URL(key);
        if (url.origin!=='https://frcscout.app') throw Error('Enter an FRC Vision Scout link or match key.');
        key = url.searchParams.get('match') || url.pathname.match(/^\/match\/([^/]+)/)?.[1] || '';
      }
      if (video) {
        message('scoutStatus','Downloading video for '+key+'…');
        const result = await pullVideo(key);
        message('scoutStatus',result.status==='imported'?'Saved video for '+key+'.':'Video for '+key+' is already in the library.');
        return;
      }
      message('scoutStatus','Pulling match…');
      results = await pullMatch(key);
    }
    await reload();
    const total = status => results.filter(r=>r.status===status).length;
    const failed = results.filter(r=>r.status==='failed');
    const problem = failed.length ? ' Check the ZIP for missing or mismatched files in '+(failed[0].folder || 'the main folder')+'.' : '';
    message('scoutStatus',total('imported')+' imported, '+total('unchanged')+' unchanged, '+failed.length+' failed.'+problem,!!failed.length);
  },'scoutStatus');
}
el('scoutImport').onsubmit = event => {
  event.preventDefault();
  importScouting();
};
el('chooseScoutZip').onclick = () => el('scoutZip').click();
el('scoutZip').onchange = event => {
  const file = event.target.files[0];
  event.target.value = '';
  if (file) importScouting(file);
};
async function reload() {
  const data = await post('/api/catalog');
  el('scoutCount').textContent = data.scouting.length ? data.scouting.length.toLocaleString()+(data.scouting.length===1?' match':' matches')+' in the library. Open SQL and choose Scouting results.' : '';
  revision = data.revision;
  el('moveResult').hidden = true;
  entries = data.entries;
  recordings = data.recordings;
  robotNotes = data.robot_notes;
  devices = data.devices;
  sessions = new Map();
  robots = new Map();
  const events = new Map(), sources = new Map(), labels = new Map();
  for (const entry of entries) {
    const info = recordings[entry.sha256];
    if (!sessions.has(info.session_id)) sessions.set(info.session_id,[]);
    sessions.get(info.session_id).push(entry);
    robots.set(info.robot_id,entry.metadata);
    labels.set(info.robot_id,robotLabel(entry.metadata));
    const event = eventKey(info);
    events.set(event?'event:'+event:'none',event || 'No event');
    sources.set(info.source_label,info.source_label);
  }
  const sort = map => new Map([...map].sort((a,b)=>order.compare(a[1],b[1])));
  options('byRobot',sort(labels),'All robots');
  options('byEvent',sort(events),'All events');
  options('bySource',sort(sources),'All sources');
  const choices = sort(labels);
  choices.set('new','New robot');
  options('robot',choices);
  options('moveRobot',choices,'Choose a robot');
  for (const item of queue) {
    if (!item.receipt) continue;
    const info = recordings[item.receipt.sha256];
    if (info) {
      item.assigned = robots.get(info.robot_id);
      item.receipt.session = sessions.get(info.session_id)[0].metadata.session;
    }
  }
  robotChanged();
  filterLibrary();
  showMatchProblems();
  showCloud(data.cloud,data.uploads);
}

function robotLinks(robot) {
  return Object.values(recordings).filter(info=>info.robot_id===robot).map(info=>info.link);
}
function showMatchProblems() {
  const rows = [];
  for (const [id,logs] of sessions) {
    const {session,team} = logs[0].metadata;
    const links = robotLinks(recordings[logs[0].sha256].robot_id);
    const problems = new Map();
    for (const {link} of logs.map(log=>recordings[log.sha256])) {
      if (!link.problem || isEarlierPlay(link,links)) continue;
      const key = link.match_key||link.numbered_key;
      problems.set(problemText(link,team),key?matchName(key):'');
    }
    for (const [text,match] of problems) {
      const name = node('a','',session);
      name.href = '#session/'+id;
      rows.push({session,item:row('problem',name,match,text)});
    }
  }
  rows.sort((a,b)=>order.compare(a.session,b.session));
  el('matchProblems').hidden = !rows.length;
  el('matchProblemCount').textContent = rows.length;
  el('matchProblemRows').replaceChildren(row('problem head','Session','Match','Problem'),...rows.map(r=>r.item));
}

function robotChanged() {
  const creating = value('robot')==='new';
  el('newRobot').hidden = !creating;
  for (const input of el('newRobot').querySelectorAll('input')) input.disabled = !creating;
  el('addRobot').hidden = creating;
  el('robotPicker').hidden = !robots.size;
  showConflicts();
  suggestSessions();
}
function suggestSessions() {
  const names = new Set();
  for (const entry of entries) {
    if (recordings[entry.sha256].robot_id===value('robot')) names.add(entry.metadata.session);
  }
  for (const item of queue) if (item.session) names.add(item.session);
  if (value('session')) names.add(value('session'));
  el('sessionNames').replaceChildren(...[...names].map(name=>new Option(name,name)));
}
el('robot').onchange = () => {
  preferDetected = false;
  robotChanged();
};
el('addRobot').onclick = () => {
  el('robot').value = 'new';
  el('robot').onchange();
  el('robotName').focus();
};
el('choose').prepend(icon('plus'));
el('choose').onclick = () => el('files').click();
el('chooseFolder').onclick = () => el('folder').click();
for (const picker of [el('files'),el('folder')]) {
  picker.onchange = () => task(async()=>{
    const files = [...picker.files].filter(file=>/\.(wpilog|hoot)$/i.test(file.name));
    picker.value = '';
    if (!files.length) throw Error('No logs found. Choose WPILog or Hoot files.');
    if (picker===el('folder')) files.sort((a,b)=>order.compare(a.webkitRelativePath,b.webkitRelativePath));
    for (const [index,file] of files.entries()) {
      message('notice','Reading log details '+(index+1)+' of '+files.length);
      const hint = await preview(file).catch(()=>({}));
      queue.push({file,session:'',hint});
    }
    message('notice');
    showQueue();
  });
}
function batchRobot() {
  return robots.get(value('robot')) || {
    robot:value('robotName'),
    team:Number(value('team')),
    season:Number(value('season')),
  };
}
function showConflicts() {
  const target = batchRobot();
  el('importRobot').textContent = !el('uploadButton').hidden && target.robot ? 'Robot · '+target.robot : '';
  let conflicts = 0;
  for (const item of queue) {
    if (item.receipt) continue;
    const conflict = ['team','season'].some(key=>item.detected[key] && target[key] && item.detected[key]!==target[key]);
    item.status.closest('.queue').classList.toggle('conflict',conflict && !preferDetected);
    if (conflict) conflicts++;
  }
  if (!conflicts && queue.some(item=>!item.receipt)) preferDetected = false;
  el('conflicts').hidden = !conflicts;
  el('useDetected').textContent = preferDetected ? 'Undo' : 'Use detected values';
  message('warning',preferDetected ? 'Using the detected team and season where available.' :
    count(conflicts,'log')+(conflicts===1?' differs':' differ')+' from the chosen team or season.');
  return conflicts && !preferDetected;
}
el('robotName').oninput = el('team').oninput = el('season').oninput = () => {
  preferDetected = false;
  showConflicts();
};
el('useDetected').onclick = () => {
  preferDetected = !preferDetected;
  showConflicts();
};
el('session').oninput = () => {
  for (const input of el('queue').querySelectorAll('input')) input.placeholder = value('session')||'Automatic';
  suggestSessions();
};
el('more').onclick = () => {
  queue = [];
  if (preferDetected) el('team').value = el('season').value = '';
  preferDetected = false;
  el('session').value = '';
  el('queue').scrollTop = 0;
  showQueue();
};
function showQueue() {
  detectTeams(queue);
  const completed = queue.filter(item=>item.receipt).length;
  const pending = queue.length-completed;
  const done = completed>0 && !pending;
  const failed = queue.filter(item=>item.error).length;
  el('pending').hidden = !queue.length;
  el('defaultSession').hidden = !pending;
  el('uploadButton').hidden = done;
  el('uploadButton').textContent = failed ? 'Retry failed logs' : 'Import logs';
  el('reviewImport').hidden = !queue.some(item=>item.receipt && !item.receipt.duplicate);
  el('more').textContent = done ? 'Import more' : 'Start over';
  el('importOptions').hidden = done;
  el('chooseFolder').hidden = !('webkitdirectory' in el('folder'));
  el('choose').className = queue.length ? '' : 'primary';
  const summary = [];
  for (const key of ['team','season']) {
    const counts = new Map();
    for (const {detected} of queue) {
      const v = detected[key];
      if (v) counts.set(v,(counts.get(v)||0)+1);
    }
    const sorted = [...counts].sort((a,b)=>b[1]-a[1]);
    const all = sorted[0]?.[1]===queue.length;
    el(key).placeholder = !counts.size ? 'Optional' : all ? sorted[0][0] : 'Per log';
    for (const [v,n] of sorted) {
      summary.push((key==='team'?'Team ':'')+v+(all?'':' ('+count(n,'log')+')'));
    }
  }
  el('queue').replaceChildren(row('queue head','File','Session name',''));
  for (const item of queue) {
    const file = node('span','',item.file.name);
    file.title = item.file.webkitRelativePath || item.file.name;
    const {team,season} = item.receipt ? item.assigned : item.detected;
    const details = [team ? 'Team '+team : 'Team unknown',season || 'Year unknown'];
    if (item.receipt) details.unshift(item.assigned.robot);
    if (!item.receipt && item.hint.hoot && team) details.push('Team from WPILog');
    file.append(node('small','',details.join(' · ')));
    item.status = node('small',item.error?'error':'',item.error);
    file.append(item.status);
    if (item.receipt) {
      const receipt = item.receipt;
      item.status.textContent = receipt.duplicate ? 'Already imported' : count(receipt.observations,'sample');
      const view = node('a','flat','View in library');
      const info = recordings[receipt.sha256];
      if (info) view.href = '#session/'+info.session_id;
      else view.href = '#library';
      el('queue').append(row('queue',file,receipt.session,view));
      continue;
    }
    const label = node('label'), input = node('input');
    input.setAttribute('aria-label','Session name for '+item.file.name);
    input.setAttribute('list','sessionNames');
    input.maxLength = 256;
    input.placeholder = value('session')||'Automatic';
    input.value = item.session;
    input.oninput = () => item.session=input.value;
    input.onchange = suggestSessions;
    label.append(node('small','','Session name'),input);
    const remove = button('Remove',()=>{
      queue = queue.filter(other=>other!==item);
      showQueue();
    });
    remove.setAttribute('aria-label','Remove '+item.file.name+' from import');
    el('queue').append(row('queue',file,label,remove));
  }
  showConflicts();
  suggestSessions();
  message('uploaded',failed ? completed+' of '+queue.length+' in library · '+failed+' failed' :
    done ? count(completed,'log')+' in library' : [count(pending,'log')+' selected',...summary].join(' · '));
}
el('upload').onsubmit = event => {
  event.preventDefault();
  if (!queue.length) { el('files').click(); return; }
  task(async()=>{
    const robot = batchRobot();
    if (!robot.robot) throw Error('Enter a robot name.');
    if (showConflicts() && !confirm(el('warning').textContent+' Import with the chosen values anyway?')) return;
    const pending = queue.filter(item=>!item.receipt);
    for (const [index,item] of pending.entries()) {
      const params = new URLSearchParams({robot:robot.robot,filename:item.file.name});
      item.assigned = {robot:robot.robot};
      for (const key of ['team','season']) {
        const v = preferDetected ? item.detected[key] || robot[key] : robot[key] || item.detected[key];
        item.assigned[key] = v;
        if (v) params.set(key,v);
      }
      const session = item.session.trim()||value('session');
      if (session) params.set('session',session);
      item.status.className = '';
      const progress = text=>{
        item.status.textContent = text;
        message('uploaded',text+' · '+(index+1)+' of '+pending.length+' · '+item.file.name);
      };
      item.status.scrollIntoView({block:'nearest'});
      try {
        item.receipt = await uploadLog('/api/logs?'+params,item.file,progress);
        item.status.textContent = item.receipt.duplicate ? 'Already imported' : 'Imported';
        item.error = '';
      } catch (error) {
        item.error = error.message;
        item.status.textContent = item.error;
        item.status.className = 'error';
        if (mode==='bearer' && !token) { showQueue(); throw error; }
      }
    }
    try {
      await reload();
      const assigned = new Set(queue.map(item=>item.receipt && recordings[item.receipt.sha256].robot_id));
      if (assigned.size===1 && queue[0].receipt) {
        el('robot').value = recordings[queue[0].receipt.sha256].robot_id;
        robotChanged();
      }
    } finally {
      showQueue();
      el('uploaded').scrollIntoView({block:'nearest'});
    }
  });
};

// The Library links to whole sessions, but selection always starts with exact file matches.
function filterLibrary() {
  checked.clear();
  const term = value('search').toLowerCase();
  const robot = value('byRobot'), event = value('byEvent'), source = value('bySource');
  const filtering = !!(term||robot||event||source);
  const matches = [];
  let total = 0;
  for (const [id,logs] of sessions) {
    const m = logs[0].metadata;
    if (robot && recordings[logs[0].sha256].robot_id!==robot) continue;
    const common = !term || [m.session,robotLabel(m),m.date,m.notes,m.knowledge].join(' ').toLowerCase().includes(term);
    const matching = logs.filter(log=>{
      if (subset && !subset.has(log.sha256)) return false;
      const info = recordings[log.sha256], key = eventKey(info);
      if (event && event!==(key?'event:'+key:'none')) return false;
      if (source && info.source_label!==source) return false;
      return common || [log.filename,info.source_label,info.event,info.event_code,info.match_number]
        .join(' ').toLowerCase().includes(term);
    });
    if (!matching.length) continue;
    total += matching.length;
    matches.push({id,m,logs,matching});
  }
  matches.sort((a,b)=>order.compare(b.m.date||'',a.m.date||'')||
    order.compare(a.m.session,b.m.session)||order.compare(robotLabel(a.m),robotLabel(b.m)));
  message('matches',count(matches.length,'session')+' · '+count(total,'log'));
  el('clearFilters').hidden = !filtering;
  el('selectLogs').disabled = !entries.length;
  el('selectLogs').textContent = selecting ? 'Cancel selection' : 'Select logs';
  el('selectLogs').setAttribute('aria-pressed',String(selecting));
  el('selection').hidden = !selecting || !total;
  const list = el('sessions');
  if (!matches.length) {
    list.replaceChildren(node('div','pad',entries.length?'No matching sessions.':'No logs yet. Import logs to start a session.'));
    return;
  }
  if (selecting) {
    showSelection(list,matches);
    return;
  }
  list.replaceChildren(row('session head','Session','Robot','Date','Logs',''));
  for (const {id,m,logs,matching} of matches) {
    const link = node('a','list session');
    link.href = '#session/'+id;
    const name = node('span');
    name.append(node('b','',m.session));
    const events = new Set(logs.map(log=>eventKey(recordings[log.sha256])).filter(Boolean));
    name.append(node('small','',[...events].join(' · ')));
    link.append(name,node('span','',robotLabel(m)),node('span','',m.date||'—'),
      node('span','',matching.length===logs.length ? count(logs.length,'log') :
        matching.length+' of '+count(logs.length,'log')),icon('next'));
    list.append(link);
  }
}
function showSelection(list,matches) {
  const all = el('allLogs'), groups = [], files = [];
  function updateBox(box,items) {
    const n = items.reduce((sum,item)=>sum+Number(item.checked),0);
    box.checked = n===items.length;
    box.indeterminate = n>0 && n<items.length;
    return n;
  }
  function sync() {
    const extra = checked.size-updateBox(all,files);
    message('selectedCount',count(checked.size,'log')+' selected'+(extra?' · '+extra+' outside filters':''));
    el('changeRobot').disabled = !checked.size;
  }
  function toggle(items,on) {
    for (const item of items) {
      item.checked = on;
      if (on) checked.add(item.value);
      else checked.delete(item.value);
    }
  }
  function checkbox(label) {
    const box = node('input');
    box.type = 'checkbox';
    box.setAttribute('aria-label',label);
    return box;
  }
  list.replaceChildren();
  for (const {m,logs,matching} of matches) {
    const group = node('div','pickGroup');
    const heading = node('label','check');
    const box = checkbox('Select matching logs in '+m.session+' for '+robotLabel(m));
    const title = node('span','',m.session);
    title.append(node('small','',robotLabel(m)));
    heading.append(box,title,node('small','',matching.length===logs.length ? count(logs.length,'log') :
      matching.length+' of '+logs.length+' match'));
    group.append(heading);
    function file(log,parent,matched) {
      const label = node('label','check file');
      const input = checkbox(log.filename);
      input.value = log.sha256;
      input.onchange = ()=>{
        toggle([input],input.checked);
        if (matched) updateBox(box,items);
        sync();
      };
      label.append(input,node('span','',log.filename),node('small','',recordings[log.sha256].source_label));
      parent.append(label);
      return input;
    }
    const items = matching.map(log=>file(log,group,true));
    for (const input of items) files.push(input);
    box.onchange = ()=>{ toggle(items,box.checked); sync(); };
    groups.push({box,items});
    if (matching.length!==logs.length) {
      const other = node('details'), included = new Set(matching);
      other.append(node('summary','','Other logs in this session'));
      for (const log of logs) if (!included.has(log)) file(log,other,false);
      group.append(other);
    }
    list.append(group);
  }
  all.onchange = ()=>{
    toggle(files,all.checked);
    for (const {box,items} of groups) updateBox(box,items);
    sync();
  };
  sync();
}
el('selectLogs').onclick = ()=>{
  selecting = !selecting;
  filterLibrary();
};

// Limit review to a known set of files without losing the user's Library filters.
function viewFiles(title,hashes) {
  const filters = [...el('filters').elements];
  if (!subset) savedFilters = filters.map(input=>input.value);
  subset = new Set(hashes);
  el('filters').reset();
  el('subset').hidden = false;
  el('subsetName').textContent = title;
  el('moveResult').hidden = true;
  selecting = true;
  filterLibrary();
  location.hash = 'library';
}
el('leaveSubset').onclick = ()=>{
  subset = null;
  el('subset').hidden = true;
  [...el('filters').elements].forEach((input,i)=>{ input.value = savedFilters[i]; });
  selecting = false;
  filterLibrary();
};
el('reviewImport').onclick = ()=>viewFiles('Imported logs',
  queue.filter(item=>item.receipt && !item.receipt.duplicate).map(item=>item.receipt.sha256));

function resetReview() {
  moveRequest = null;
  el('moveReview').hidden = true;
  el('confirmMove').textContent = 'Review changes';
  el('confirmMove').disabled = false;
  message('moveStatus');
}
el('moveForm').oninput = resetReview;
el('moveRobot').onchange = ()=>{
  resetReview();
  el('moveNew').hidden = el('moveNew').disabled = value('moveRobot')!=='new';
};
el('changeRobot').onclick = ()=>{
  const counts = new Map();
  for (const hash of checked) {
    const id = recordings[hash].robot_id;
    counts.set(id,(counts.get(id)||0)+1);
  }
  el('moveSources').replaceChildren();
  for (const [id,n] of counts) {
    el('moveSources').append(node('p','',count(n,'log')+' from '+robotLabel(robots.get(id))));
  }
  el('moveForm').reset();
  for (const key of ['Team','Season']) {
    const values = new Set([...counts.keys()].map(id=>robots.get(id)[key.toLowerCase()]));
    el('move'+key).value = values.size===1 ? [...values][0]??'' : '';
  }
  el('moveRobot').onchange();
  el('moveDialog').showModal();
};
el('moveDialog').oncancel = event=>{ if (busy) event.preventDefault(); };

function reviewMove(request,groups) {
  const review = el('moveReview');
  review.replaceChildren();
  review.hidden = false;
  const n = groups.reduce((sum,g)=>sum+g.hashes.length,0);
  if (n<checked.size) review.append(node('p','',count(checked.size-n,'log')+' already assigned to '+robotLabel(request)+'.'));
  el('confirmMove').disabled = !n;
  message('moveStatus');
  if (!n) return;
  review.append(node('strong','','Move '+count(n,'log')+' to '+robotLabel(request)));
  const changed = groups.some(g=>{
    const m = sessions.get(g.from)[0].metadata;
    return m.team!==request.team || m.season!==request.season;
  });
  if (changed) review.append(node('p','caution','The team or season will change for some logs.'));
  const splits = groups.filter(g=>g.split).length;
  const renamed = groups.filter(g=>g.session!==sessions.get(g.from)[0].metadata.session).length;
  if (splits) review.append(node('p','caution',count(splits,'session')+
    ' will split. Notes, knowledge and edits stay with the original logs. Moved logs use recorded details. Timing will be recalculated for both groups.'));
  if (renamed) review.append(node('p','caution',count(renamed,'session')+
    ' will be renamed to keep sessions with the same name separate.'));
  if (!el('cloud').hidden) review.append(node('p','','This changes only this library. Update any copies on the team server separately.'));
  const contents = node('div','reviewGroups');
  for (const g of groups) {
    const logs = sessions.get(g.from), m = logs[0].metadata;
    const details = node('details'), moving = new Set(g.hashes);
    const name = m.session===g.session ? m.session : m.session+' → '+g.session;
    details.append(node('summary','',name+' · '+m.robot+' · '+(g.split ?
      'Split · '+moving.size+' of '+count(logs.length,'log') : count(logs.length,'log'))));
    for (const log of logs) details.append(node('small','',
      (moving.has(log.sha256)?'Move · ':'Keep · ')+log.filename));
    contents.append(details);
  }
  review.append(contents);
  el('confirmMove').textContent = 'Move '+count(n,'log');
  moveRequest = request;
}
el('moveForm').onsubmit = event=>{
  event.preventDefault();
  task(async()=>{
    const send = request=>post('/api/move-logs',JSON.stringify(request),'application/json');
    if (!moveRequest) {
      const {robot,team,season} = robots.get(value('moveRobot')) || {
        robot:value('moveName'),team:Number(value('moveTeam'))||null,season:Number(value('moveSeason'))||null
      };
      const request = {revision,hashes:[...checked],robot,team,season,apply:false};
      message('moveStatus','Checking sessions…');
      reviewMove(request,await send(request));
      return;
    }
    message('moveStatus','Moving logs…');
    const groups = await send({...moveRequest,apply:true});
    const hashes = groups.flatMap(g=>g.hashes);
    const result = 'Moved '+count(hashes.length,'log')+' to '+robotLabel(moveRequest)+'.';
    el('moveDialog').close();
    selecting = false;
    try {
      await reload();
      showQueue();
    } catch {
      filterLibrary();
      message('notice',result+' Refresh the library to see the changes.',true);
      return;
    }
    message('moved',result);
    el('viewMoved').onclick = ()=>viewFiles('Moved logs',hashes);
    el('moveResult').hidden = false;
    route();
  },'moveStatus');
};

el('filters').onsubmit = event=>event.preventDefault();
el('filters').oninput = filterLibrary;
el('clearFilters').onclick = () => {
  el('filters').reset();
  filterLibrary();
  el('search').focus();
};
el('refresh').onclick = () => task(async()=>{
  message('notice','Refreshing library…');
  await reload();
  showQueue();
  message('notice');
});
el('back').prepend(icon('back'));
el('importLink').prepend(icon('plus'));

function reprocess(log, status) {
  task(async()=>{
    status.textContent = 'Reprocessing…';
    try {
      const receipt = await post('/api/reprocess',JSON.stringify({sha256:log.sha256}),'application/json');
      await reload();
      route();
      message('notice','Reprocessed '+log.filename+' · '+count(receipt.observations,'sample'));
    } finally {
      status.textContent = '';
    }
  });
}

function showDetail() {
  const m = selected[0].metadata;
  el('sessionName').textContent = m.session;
  const data = selected.map(log=>recordings[log.sha256]);
  const number = data.find(info=>info.match_number>0)?.match_number;
  const facts = new Set([robotLabel(m),m.date,...data.flatMap(i=>[i.event,i.event_code]),number && 'Match '+number]);
  el('sessionInfo').textContent = [...facts].filter(Boolean).join(' · ');
  el('recordings').replaceChildren(row('logs head','File','Source','Duration','Timing'));
  const links = robotLinks(data[0].robot_id);
  for (const log of selected) {
    const info = recordings[log.sha256];
    const duration = info.duration_us<1000 ? info.duration_us+' µs' :
      (info.duration_us/1e6).toLocaleString(undefined,{maximumFractionDigits:3})+' s';
    const timing = info.offset_us==null ? (selected.length===1?'Single log':'Unaligned') : 'Aligned';
    const detail = node('details');
    detail.append(node('summary','',log.filename));
    const reference = selected.find(other=>recordings[other.sha256].source_id===info.reference_source_id);
    const method = {source_reference:'Reference clock',clock_anchor:'Wall clock',state_transitions:'Enable transitions'}[info.alignment_method];
    const revision = info.decoder_revision;
    for (const text of [count(info.observations,'sample'),info.event,info.event_code,
      linkText(info.link,links),isEarlierPlay(info.link,links)?'':problemText(info.link,m.team),
      method,reference && reference!==log && info.offset_us!=null ? 'Aligned to '+reference.filename : '',
      info.residual_us==null?'':'Clock disagreement '+info.residual_us.toLocaleString()+' µs',
      info.alignment_warning,
      info.declarations==null?'':count(info.declarations,'field'),
      info.unsupported_frames ? count(info.unsupported_frames,'unsupported frame') : '',
      info.out_of_order_frames ? count(info.out_of_order_frames,'out-of-order frame') : '',
      info.recovered_tail ? 'The decoder recovered a partial file ending.' : '',
      revision ? 'Decoder '+revision.slice(0,8)+(revision!==info.current_revision?' · Update available':'')
               : 'Reprocess to see import details.',
      info.offset_us==null?'':'Clock offset '+info.offset_us.toLocaleString()+' µs',
      'Source ID '+info.source_id,'SHA-256 '+log.sha256]) {
      if (text) detail.append(node('small','',text));
    }
    const status = node('output');
    const action = button('Reprocess log',()=>reprocess(log,status));
    action.setAttribute('aria-label','Reprocess log '+log.filename);
    detail.append(action,status);
    el('recordings').append(row('logs',detail,info.source_label,duration,
      node('span',info.offset_us==null?'muted':'good',timing)));
  }
  el('annotations').replaceChildren();
  for (const [title,body] of [['Session notes',m.notes],['Team knowledge',m.knowledge]]) {
    if (body) el('annotations').append(node('h2','',title),node('p','',body));
  }
  const robot = data[0].robot_id;
  el('robotNotes').textContent = robotNotes[robot] || 'No notes for this robot.';
  const named = devices.filter(d=>d.robot_id===robot);
  el('devices').hidden = !named.length;
  table('deviceRows',['Device','Name','Source','Recordings'],
    named.map(d=>[d.device,d.name,d.source_label,d.recordings]));
}
el('editRobot').onclick = () => {
  el('robotScope').textContent = 'Shown in every session for '+robotLabel(selected[0].metadata)+'.';
  el('robotText').value = robotNotes[recordings[selected[0].sha256].robot_id] ?? '';
  message('robotSaved');
  el('robotDetails').showModal();
};
el('robotDetails').oncancel = event => { if (busy) event.preventDefault(); };
el('robotForm').onsubmit = event => {
  event.preventDefault();
  task(async()=>{
    const robot_id = recordings[selected[0].sha256].robot_id, body = el('robotText').value;
    message('robotSaved','Saving changes…');
    await post('/api/robot-notes',JSON.stringify({robot_id,expected:robotNotes[robot_id]??'',body}),'application/json');
    robotNotes[robot_id] = body;
    el('robotDetails').close();
    showDetail();
    message('notice','Changes saved.');
  },'robotSaved');
};
el('edit').onclick = () => {
  const m = selected[0].metadata;
  for (const key of ['date','event','notes','knowledge']) el(key).value = m[key]??'';
  el('eventCode').value = m.event_code??'';
  el('match').value = m.match_number??'';
  message('saved');
  el('details').showModal();
};
el('details').oncancel = event => { if (busy) event.preventDefault(); };
el('metadata').onsubmit = event => {
  event.preventDefault();
  task(async()=>{
    const original = selected[0], expected = original.metadata;
    const metadata = {...expected,date:value('date')||null,event:value('event')||null,
      event_code:value('eventCode').toLowerCase()||null,
      match_number:value('match')?Number(value('match')):null,
      notes:el('notes').value,knowledge:el('knowledge').value};
    const entry = {...original,metadata};
    message('saved','Saving changes…');
    const updated = await post('/api/metadata',JSON.stringify({entry,expected}),'application/json');
    for (const log of selected) log.metadata = updated.metadata;
    el('details').close();
    try {
      await reload();
      route();
      message('notice','Changes saved.');
    } catch {
      route();
      message('notice','Changes saved. Refresh the library to see the latest recording details.',true);
    }
  },'saved');
};

function showCloud(address,uploads) {
  el('cloud').hidden = !address;
  if (!address) return;
  el('cloudAddress').textContent = address;
  const byHash = new Map(uploads.map(item=>[item.sha256,item]));
  const rows = entries.map(e=>byHash.get(e.sha256)||{status:'pending'});
  const sent = rows.filter(item=>item.status==='uploaded').length;
  el('cloudSummary').textContent = sent+' of '+entries.length+' uploaded';
  el('push').hidden = !entries.length;
  el('push').textContent = rows.some(item=>item.status==='failed')?'Retry cloud upload':'Upload to cloud';
  const labels = {uploaded:'Uploaded',pending:'Pending',failed:'Failed',conflict:'Needs review'};
  table('cloudRows',['Robot and session','Log','Status','Details'],entries.map((e,i)=>{
    const status = rows[i];
    return [robotLabel(e.metadata)+' / '+e.metadata.session,e.filename,labels[status.status]||status.status,status.message||''];
  }));
}
el('push').onclick = () => task(async()=>{
  message('pushStatus','Sending logs to the cloud…');
  const statuses = await post('/api/push');
  const failed = statuses.filter(s=>s.status==='failed').length;
  const conflicts = statuses.filter(s=>s.status==='conflict').length;
  const problems = [];
  if (failed) problems.push(failed+' failed. Check the details and retry.');
  if (conflicts) problems.push(count(conflicts,'conflict')+' to review. Cloud edits are kept.');
  message('pushStatus',problems.join(' ')||'Cloud upload finished.',problems.length>0);
  await reload();
},'pushStatus');

function duckdbConnection(uri) {
  el('openDuckDB').hidden = false;
  el('openDuckDB').onclick = () => {
    message('copyStatus');
    el('duckdb').showModal();
  };
  el('quackAddress').textContent = uri;
  el('quackTeam').hidden = mode !== 'team';
  el('quackCli').hidden = mode === 'team';

  const address = "'" + uri.replaceAll("'", "''") + "'";
  function showExample() {
    const python = value('quackClient') === 'python';
    message('copyStatus');
    el('copyExample').textContent = python ? 'Copy Python' : 'Copy SQL';
    el('quackHelp').textContent = python
      ? 'Install duckdb==2.0.0 and enter your token when prompted.'
      : 'Set HAWK_LOG_CLIENT_TOKEN to your personal token before starting the DuckDB 2.0.0 CLI.';
    el('quackExample').textContent = python ? `from getpass import getpass
import duckdb

with duckdb.connect() as db:
    db.execute("INSTALL httpfs; INSTALL quack")
    db.execute("LOAD httpfs; LOAD quack")
    rows = db.execute(
        "FROM quack_query(?, ?, token=?)",
        [
            ${JSON.stringify(uri)},
            "SELECT filename, observations FROM sources LIMIT 10",
            getpass("Personal token: "),
        ],
    ).fetchall()
    print(rows)` : `INSTALL httpfs;
INSTALL quack;
LOAD httpfs;
LOAD quack;

CREATE OR REPLACE SECRET hawk_session (
    TYPE quack,
    TOKEN getenv('HAWK_LOG_CLIENT_TOKEN'),
    SCOPE ${address}
);
ATTACH ${address} AS hawk;
SELECT filename, observations FROM hawk.sources LIMIT 10;`;
  }
  el('quackClient').onchange = showExample;
  showExample();
  el('copyAddress').onclick = async () => message('copyStatus',await copyText(el('quackAddress')));
  el('copyExample').onclick = async () => message('copyStatus',await copyText(el('quackExample')));
}
if (document.body.dataset.quack) duckdbConnection(document.body.dataset.quack);

const examples = {
  'Imported logs': 'SELECT robot, session, filename, source_label, event, event_code, match_number, observations\nFROM sources ORDER BY robot, session, filename',
  'Fields': 'SELECT DISTINCT name, declared_type FROM fields ORDER BY name',
  'Game periods': 'SELECT session, filename, mode, periods.start_us, stop_us\nFROM periods JOIN sources USING (source_id) ORDER BY session, filename, periods.start_us',
  'Battery voltage': "SELECT session, filename, sum(finite_count) AS samples, min(min_value) AS low, max(max_value) AS high\nFROM signal_summaries WHERE name = '/SystemStats/BatteryVoltage' AND declared_type = 'double'\nGROUP BY source_id, session, filename ORDER BY session, filename",
  'Scouting results': 'SELECT match_key, team, slot, fuel_est, fuel_low, fuel_high, distance_m, confidence, withheld\nFROM scout_teams ORDER BY match_key, slot LIMIT 100',
  'Raw samples': 'SELECT filename, name, source_time_us, value_double, value_bigint, value_boolean, value_varchar\nFROM records ORDER BY source_id, source_sequence LIMIT 100',
  'Aligned samples': `<!--aligned-samples-->`
};
for (const name of Object.keys(examples)) el('examples').add(new Option(name,name));
el('code').oninput = () => {
  el('results').hidden = true;
  el('examples').selectedIndex = -1;
  message('status');
};
el('examples').onchange = () => {
  const sql = examples[value('examples')];
  el('code').value = sql;
  el('code').rows = Math.max(5,Math.min(18,sql.split('\n').length+1));
  el('results').hidden = true;
  message('status');
};
el('examples').onchange();
el('query').onsubmit = event => {
  event.preventDefault();
  task(async()=>{
    const start = performance.now();
    message('status','Running query…');
    el('results').hidden = true;
    const sql = el('code').value;
    const data = await post('/api/query',sql);
    table('results',data.columns,data.rows);
    let status = count(data.rows.length,'row')+' in '+Math.round(performance.now()-start)+' ms';
    if (sql===examples['Aligned samples']) {
      const time = data.columns.findIndex(c=>c.name==='session_time_us');
      if (!data.rows.length) status = 'Import a log to see samples.';
      else if (data.rows[0][time]===null) status += ' · No aligned logs yet. Showing one log on its own clock.';
      else status += ' · Up to 50 samples per log, ordered by session time.';
    }
    if (!data.complete) status += ' · Result truncated. Narrow the query to see more.';
    message('status',status);
  },'status');
};

function connect() {
  task(async()=>{
    message('notice','Loading library…');
    try {
      await reload();
    } catch (error) {
      if (mode==='bearer') token = '';
      else if (!robots.size) {
        options('robot',new Map([['new','New robot']]));
        robotChanged();
      }
      route();
      throw error;
    }
    showQueue();
    message('notice');
    route();
  });
}
el('credentials').onsubmit = event => {
  event.preventDefault();
  token = value('token');
  el('token').value = '';
  connect();
};
el('destination').textContent = mode==='local' ? 'Save WPILog and Hoot files on this laptop.' :
  'Add WPILog and Hoot files to the team library.';
window.onhashchange = () => {
  if (!busy) message('notice');
  route();
};
if (mode==='team' && !location.hash) location.replace('/tokens');
else if (mode==='bearer') route();
else connect();
