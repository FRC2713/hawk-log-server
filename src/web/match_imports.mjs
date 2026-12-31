const backoff = [5,15,45];
const transient = new Set([429,502,503,504]);

// Stop interrupts a pause. Let an in-flight import finish so we know its outcome.
function pause(seconds,signal) {
  return new Promise(resolve=>{
    const timer = setTimeout(finish,seconds*1000);
    signal.addEventListener('abort',finish,{once:true});
    function finish() {
      clearTimeout(timer);
      signal.removeEventListener('abort',finish);
      resolve();
    }
  });
}

export async function importMatches(keys,{video,pull,signal,progress,wait=pause}) {
  const failed = new Map(), unavailable = new Map(), retry = [];
  let imported = 0, existing = 0, checked = 0;

  async function attempt(key,final) {
    const report = text=>progress(text+' · '+checked+' of '+keys.length+' checked · '+imported+' imported');
    if (video && checked) {
      const seconds = 2+Math.floor(Math.random()*4);
      report('Waiting '+seconds+' seconds before '+key);
      await wait(seconds,signal);
    }
    for (let i=0; !signal.aborted; i++) {
      const action = final || i ? 'Retrying ' : video ? 'Downloading video for ' : 'Importing ';
      report(action+key);
      if (!final && !i) checked++;
      try {
        const result = await pull(key);
        if (result.status==='imported') imported++;
        else existing++;
        failed.delete(key);
        return;
      } catch (error) {
        const {status,message} = error;
        if (status===404) {
          failed.delete(key);
          unavailable.set(key,video?message:'Unavailable on FRC Vision Scout');
          return;
        }
        const temporary = video && transient.has(status);
        // An unclassified downloader failure gets only the final pass.
        const deferred = video && status===424;
        if (!temporary && !deferred && ![400,422,503].includes(status)) {
          throw Error(imported+' imported. '+message);
        }
        failed.set(key,message);
        if (signal.aborted || final) return;
        if (temporary && i<backoff.length) {
          report(key+' — '+message+' Retrying in '+backoff[i]+' seconds.');
          await wait(backoff[i],signal);
        } else {
          if (temporary || deferred) retry.push(key);
          return;
        }
      }
    }
  }

  for (const key of keys) {
    if (signal.aborted) break;
    await attempt(key,false);
  }
  for (const key of retry) {
    if (signal.aborted) break;
    await attempt(key,true);
  }
  return {imported,existing,failed,unavailable,remaining:keys.length-checked};
}
