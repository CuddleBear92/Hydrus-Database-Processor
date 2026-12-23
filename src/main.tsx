import React, { useEffect, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open, save } from "@tauri-apps/plugin-dialog";
import "./styles.css";

type Member = { coverage_bytes_done?:number; coverage_bytes_total?:number; status?: string; bytes?: number; sidecars?: string[]; integrity?: string[]; counts?: Record<string,number|null>; hydrus_version?: number; metadata_error?: string; error?: string; method?: string; services?: {id:number,type:number,name:string}[]; storage_roots?: {location:string,status:string}[]; saved_search_session_records?: Record<string,Record<string,number>|null>; metadata?: Member; };
type Report = { mode?: string; status?: string; check?: string; warning?: string; members?: Record<string,Member>; files?: Record<string,Member>; source_bytes?:number; staged_core_bytes?:number; missing_required?:string[]; reference_validation?:{status:string;checks?:Record<string,number>;error?:string}; data_exports?:Record<string,{status?:string;rows?:number;unresolved?:number;skipped?:number;error?:string}>; version?:{version?:number;hydrus_version?:number}; services?: {name:string,type:number,type_pretty?:string}[]; stats?:Record<string,number>; sample_hashes?:number; sample_metadata_rows?:number; services_error?:string; stats_error?:string; pages_error?:string; sample_error?:string; current_pages?:PageNode; };
type PageNode = {name?:string;type?:number;children?:PageNode[]};
type Progress = {message:string;coverageOnly?:boolean;coverageBytesDone?:number;coverageBytesTotal?:number;tablesDone?:number;tablesTotal?:number;bytesDone?:number;bytesTotal?:number;pagesDone?:number;pagesTotal?:number;database?:string;status?:string;heartbeat?:boolean};
type LogEntry = Progress & {time:number; id:number};
type CompletedPhase = {label:string;duration:number};
type LiveStep = {message:string;phaseLabel:string;completedPhases:CompletedPhase[];finished?:boolean;coverageBytesDone?:number;coverageBytesTotal?:number;tablesDone?:number;tablesTotal?:number;status:string;since:number;lastActivity?:number;bytesDone?:number;bytesTotal?:number;pagesDone?:number;pagesTotal?:number};
const activePhase=(status?:string)=>status==="checking"||status==="copying";
function elapsed(ms:number){const seconds=Math.max(0,Math.floor(ms/1000));return [Math.floor(seconds/3600),Math.floor(seconds/60)%60,seconds%60].map(n=>String(n).padStart(2,"0")).join(":");}
type Update = {number:number;notes:string;asset:string;size:number;digest:string};
type Mode = "offline" | "api";
const labels:Record<string,string> = {
  ok:"SQLite check passed", sqlite_ok:"SQLite check passed", missing:"Missing required file", missing_rebuildable:"Missing rebuildable cache", deferred_rebuildable:"Rebuildable · skipped",
  queued:"Queued", copying:"Copying", staged:"Staged", stopped:"Stopped / incomplete", needs_staged_check:"Sidecars present · stage first", unreadable:"Unreadable", integrity_errors:"Integrity errors", failed:"Failed", checking:"Checking",
  candidate_needs_hydrus_validation:"Candidate needs Hydrus validation", candidate_has_unresolved_references:"Unresolved references", partial_salvage:"Partial salvage",
  known_checks_passed:"Known reference checks passed", issues:"Reference issues", unknown:"Unknown", connected:"Connected", unavailable:"Unavailable", access_unavailable:"API access unavailable",
  readable_rows_exported:"Readable rows exported", incomplete:"Incomplete", interrupted_or_failed:"Interrupted or failed"
};
function statusLabel(s?:string,check?:string){if(s==="ok"&&check==="quick_check")return "Quick check passed";if(s==="ok"&&check==="integrity_check")return "Full check passed";if(s==="ok"&&check==="parallel_integrity_check")return "Parallel checks passed";return labels[s??""]??s?.replaceAll("_"," ")??"Unknown";}
function tone(s?:string){return ["ok","sqlite_ok","known_checks_passed","connected","readable_rows_exported"].includes(s??"")?"ok":["failed","unreadable","integrity_errors","issues","missing","incomplete","access_unavailable","unavailable","interrupted_or_failed"].includes(s??"")?"err":"warn";}
function percent(done:number,total:number){return total<=0?"0":(Math.floor(1000*Math.min(done,total)/total)/10).toLocaleString(undefined,{maximumFractionDigits:1});}
function bytes(n?:number){if(n==null)return "Unknown";if(n<1024)return n+" B";const u=["KiB","MiB","GiB","TiB"];let v=n/1024,i=0;while(v>=1024&&i<u.length-1){v/=1024;i++;}return v.toLocaleString(undefined,{maximumFractionDigits:1})+" "+u[i];}
const names:Record<string,string>={"client.db":"Library, services and saved sessions","client.master.db":"SHA-256 hashes and tag definitions","client.mappings.db":"Local tag associations","client.caches.db":"Rebuildable cache"};
function PageTree({node}:{node?:PageNode}) {return node?.name ? <li>{node.name}{node.children?.length ? <ul>{node.children.map((c,i)=><PageTree key={i} node={c}/>)}</ul>:null}</li>:null}
function MemberDetails({member}:{member:Member}){
 const d=member.metadata??member;
 return <div className="details">
  {member.coverage_bytes_total!=null&&<p>Unique database pages read: <b>{bytes(member.coverage_bytes_done)} / {bytes(member.coverage_bytes_total)} ({percent(member.coverage_bytes_done??0,member.coverage_bytes_total)}%)</b> · read coverage, not integrity completion.</p>}
  {member.integrity?.length ? <p className={member.integrity[0]==="ok"?"ok":"err"}>{member.integrity.join("; ")}</p>:null}
  {member.error||d.metadata_error?<p className="err">{member.error??d.metadata_error}</p>:null}
  {member.sidecars?.length ? <p>Sidecars: {member.sidecars.join(", ")}</p>:null}
  {d.hydrus_version!=null?<p>Hydrus version: <b>{d.hydrus_version}</b></p>:null}
  {d.counts&&Object.entries(d.counts).length>0?<div className="count-grid">{Object.entries(d.counts).map(([k,v])=><div key={k}><span>{k}</span><strong>{v==null?"Unknown":v.toLocaleString()}</strong></div>)}</div>:null}
  {d.services?.length?<p>Services: {d.services.map(s=>s.name).join(", ")}</p>:null}
  {d.storage_roots?.map(s=><p key={s.location}><code>{s.location}</code> · {s.status}</p>)}
  {d.saved_search_session_records&&Object.keys(d.saved_search_session_records).length>0?<p>Saved search/session records: {Object.entries(d.saved_search_session_records).map(([k,v])=>k+": "+(v?Object.values(v).reduce((a,b)=>a+b,0).toLocaleString():"unknown")).join(" · ")}</p>:null}
 </div>;
}
function ReportView({report}:{report:Report}){
 const members=report.members??report.files;
 return <section className="card stack">
  <div className="row spread"><h2>Results</h2>{report.status&&<span className={"badge "+tone(report.status)}>{statusLabel(report.status)}</span>}</div>
  {report.warning&&<div className="notice">{report.warning}</div>}
  {members&&<>
   <div className="metric-grid">
    <div className="metric"><span>Database files</span><strong>{Object.values(members).filter(m=>["ok","sqlite_ok"].includes(m.status??"")).length} / 3</strong><small>Core checks passed</small></div>
    <div className="metric"><span>Detected source size</span><strong>{bytes(report.source_bytes)}</strong><small>Including rebuildable cache</small></div>
    <div className="metric"><span>Hydrus version</span><strong>{members["client.db"]?.hydrus_version??members["client.db"]?.metadata?.hydrus_version??"Unknown"}</strong><small>Not automatically upgraded</small></div>
   </div>
   {report.missing_required?.length?<p className="err">Missing: {report.missing_required.join(", ")}. Check the selected database directory.</p>:null}
   <div className="table">{Object.entries(members).map(([name,m])=><details className="db-row" key={name}><summary><div><b>{name}</b><small>{names[name]??""}</small></div><div><small>{bytes(m.bytes)}</small><span className={"badge "+tone(m.status)}>{statusLabel(m.status,report.check)}</span></div></summary><MemberDetails member={m}/></details>)}</div>
  </>}
  {report.reference_validation&&<div className="card subtle"><h3>Reference validation</h3><p className={tone(report.reference_validation.status)}>{statusLabel(report.reference_validation.status)}</p>{report.reference_validation.error&&<p>{report.reference_validation.error}</p>}{Object.entries(report.reference_validation.checks??{}).filter(([,v])=>v>0).map(([k,v])=><p key={k}>{k}: {v.toLocaleString()}</p>)}</div>}
  {report.data_exports&&<div><h3>Salvage exports</h3>{Object.entries(report.data_exports).filter(([,v])=>typeof v==="object").map(([k,v])=><div className="row spread" key={k}><span>{k.replaceAll("_"," ")}</span><span className={tone(v.status)}>{v.rows?.toLocaleString()??"Unknown"} rows · {statusLabel(v.status)} {v.unresolved? " · "+v.unresolved+" unresolved":""} {v.error??""}</span></div>)}</div>}
  {report.mode==="client_api"&&<>
   <div className="metric-grid"><div className="metric"><span>Hydrus version</span><strong>{report.version?.hydrus_version??"Unknown"}</strong></div><div className="metric"><span>Services</span><strong>{report.services?.length??"Unknown"}</strong></div><div className="metric"><span>Metadata sample</span><strong>{report.sample_metadata_rows??"Unknown"}</strong></div></div>
   {report.services?.map((s,i)=><p key={i}>{s.name} · {s.type_pretty??s.type}</p>)}
   {Object.entries(report.stats??{}).map(([k,v])=><div className="row spread" key={k}><span>{k.replaceAll("_"," ")}</span><b>{v.toLocaleString()}</b></div>)}
   {report.current_pages?.name&&<><h3>Open pages</h3><ul><PageTree node={report.current_pages}/></ul></>}
   {[report.services_error,report.stats_error,report.pages_error,report.sample_error].filter(Boolean).map((e,i)=><p className="warn" key={i}>Some API data unavailable: {e}</p>)}
  </>}
  <details><summary>Technical JSON report</summary><pre>{JSON.stringify(report,null,2)}</pre></details>
 </section>;
}
function App(){
 const [mode,setMode]=useState<Mode>("offline"),[source,setSource]=useState(""),[output,setOutput]=useState(""),[offline,setOffline]=useState(false),[full,setFull]=useState(false),[exports,setExports]=useState(true);
 const [port,setPort]=useState("45869"),[key,setKey]=useState(""),[report,setReport]=useState<Report|null>(null),[busy,setBusy]=useState(false),[error,setError]=useState(""),[progress,setProgress]=useState<Progress>({message:"Ready"}),[confirm,setConfirm]=useState(false);
 const [status,setStatus]=useState("");
 const [operationCheck,setOperationCheck]=useState<string|undefined>();
 const [workers,setWorkers]=useState(2);
 const [parallelTables,setParallelTables]=useState(false),[tableWorkers,setTableWorkers]=useState(4),[cacheMib,setCacheMib]=useState(512);
 const [forceSpace,setForceSpace]=useState(false);
 const [logError,setLogError]=useState("");
 const [version,setVersion]=useState(0),[update,setUpdate]=useState<Update|null>(null),[checkingUpdate,setCheckingUpdate]=useState(false),[installing,setInstalling]=useState(false),[showUpdates,setShowUpdates]=useState(false),[updateMessage,setUpdateMessage]=useState(""),[installedNotes,setInstalledNotes]=useState("");
 async function checkUpdate(manual=false){
  setCheckingUpdate(true);setUpdateMessage("");
  try{const result=await invoke<{available:Update|null;installed_notes:string}>("check_update");setUpdate(result.available);setInstalledNotes(result.installed_notes);if(manual&&!result.available)setUpdateMessage("You have the latest available preview.");}
  catch(e){if(manual)setUpdateMessage(String(e));}
  finally{setCheckingUpdate(false);}
 }
 async function applyUpdate(){
  if(!update||busy||installing)return;
  setInstalling(true);setUpdateMessage("Downloading and verifying update…");
  try{await invoke("install_update",{number:update.number});}
  catch(e){setUpdateMessage(String(e));setInstalling(false);}
 }

 const [steps,setSteps]=useState<Record<string,LiveStep>>({}),[log,setLog]=useState<LogEntry[]>([]);
 const [started,setStarted]=useState<number|null>(null),[now,setNow]=useState(Date.now());
 const seq=useRef(0),logBox=useRef<HTMLDivElement>(null),followLog=useRef(true);
 function record(p:Progress){
  const time=Date.now(),id=++seq.current;
  setLog(old=>[...old.slice(-499),{...p,time,id}]);
  if(!p.heartbeat&&!p.coverageOnly)setProgress(p);
  if(p.database){
   const db=p.database;
   setSteps(old=>{
    const previous=old[db];
    // Multiple table workers can emit out of order. Never move a measured
    // coverage or table-task counter backwards during one inspection.
    const coverage={
     coverageBytesTotal:p.coverageBytesTotal??previous?.coverageBytesTotal,
     coverageBytesDone:p.coverageBytesDone==null?previous?.coverageBytesDone:Math.max(previous?.coverageBytesDone??0,p.coverageBytesDone),
     tablesTotal:p.tablesTotal??previous?.tablesTotal,
     tablesDone:p.tablesDone==null?previous?.tablesDone:Math.max(previous?.tablesDone??0,p.tablesDone),
    };
    if(p.heartbeat||p.coverageOnly){
     return previous?{...old,[db]:{...previous,...coverage,lastActivity:time}}:old;
    }
    const stepStatus=p.status??previous?.status??"checking";
    // Worker updates and progress messages belong to the same database phase.
    // Only a status transition finishes that phase; queue time is not work.
    const changed=previous?.status!==stepStatus;
    const completedPhases=previous?.completedPhases??[];
    const completed=changed&&previous&&activePhase(previous.status)
     ? [...completedPhases,{label:previous.phaseLabel,duration:Math.max(0,time-previous.since)}]
     : completedPhases;
    return {...old,[db]:{...coverage,finished:previous?.finished||["ok","integrity_errors","unreadable"].includes(stepStatus),message:p.message,status:stepStatus,phaseLabel:changed?p.message:(previous?.phaseLabel??p.message),completedPhases:completed,since:changed?time:(previous?.since??time),lastActivity:previous?.lastActivity,bytesDone:p.bytesDone??undefined,bytesTotal:p.bytesTotal??undefined,pagesDone:p.pagesDone??undefined,pagesTotal:p.pagesTotal??undefined}};
   });
  }
 }
 useEffect(()=>{
  invoke("gui_ready").catch(()=>{});
  invoke<number>("preview_version").then(setVersion).catch(()=>{});
  invoke<{error?:string}>("log_status").then(s=>setLogError(s.error??"")).catch(()=>{});
  void checkUpdate();
  let disposed=false;const unsubs: (()=>void)[]=[];
  for(const p of [listen<string>("operation-log-error",e=>setLogError(e.payload)),listen<Progress>("recovery-progress",e=>record(e.payload)),listen("recovery-close-pending",()=>record({message:"Operation still active. Close again when finished."}))])p.then(u=>disposed?u():unsubs.push(u)).catch(()=>{});
  return()=>{disposed=true;unsubs.forEach(u=>u());};
 },[]);
 useEffect(()=>{if(!busy)return;const id=setInterval(()=>setNow(Date.now()),1000);return()=>clearInterval(id)},[busy]);
 useEffect(()=>{if(followLog.current&&logBox.current)logBox.current.scrollTop=logBox.current.scrollHeight;},[log]);
 async function browse(which:"source"|"output"){
  try{
   const value=await open({directory:true,multiple:false,title:which==="source"?"Select extracted Hydrus database folder":"Select parent of new recovery folder",defaultPath:which==="source"?source||undefined:output||undefined});
   if(typeof value==="string"){
    if(which==="source"){setSource(value);setReport(null);setOffline(false);}
    else setOutput(value.replace(/[\\/]$/,"")+(value.includes("\\")?"\\":"/")+"hydrus-recovery");
   }
  }catch(e){setError(String(e))}
 }
 async function run(command:string,params:Record<string,unknown>){
  if(installing)return;
  setOperationCheck(command==="inspect"?(full?(parallelTables?"parallel_integrity_check":"integrity_check"):"quick_check"):undefined);
  setBusy(true);setError("");setStatus("");setReport(null);setSteps({});setLog([]);followLog.current=true;
  const start=Date.now();setStarted(start);setNow(start);record({message:"Preparing…"});setConfirm(false);
  try{const r=await invoke<Report>(command,params);setReport(r);record({message:"Complete · Review results"});}
  catch(e){setError(String(e));record({message:"Stopped · Review error and any staged output"});}
  finally{setNow(Date.now());setBusy(false)}
 }
 async function saveReport(){
  if(!report)return;
  try{const path=await save({title:"Save a new JSON report",defaultPath:"hydrus-report.json",filters:[{name:"JSON",extensions:["json"]}]});if(path){await invoke("save_report",{path,report});setStatus("Report saved.");}}
  catch(e){setError(String(e))}
 }
 const canOffline=source.trim()!==""&&offline&&!busy&&!installing;
 const inspect=()=>run("inspect",{request:{source,full,offlineConfirmed:offline,workers:full&&parallelTables?tableWorkers:workers,parallelTables:full&&parallelTables,cacheMib}});
 const recover=()=>run("recover",{request:{source,output,offlineConfirmed:offline,exportMetadata:exports,allowLowSpace:forceSpace}});
 const checkApi=()=>{const k=key;setKey("");void run("api_inspect",{port:Number(port),key:k});};
 const coreSteps=Object.entries(steps).filter(([name])=>name!=="client.caches.db");
 const excluded=coreSteps.filter(([,s])=>["missing","needs_staged_check"].includes(s.status)).length;
 const checkTotal=3-excluded;
 const checkDone=coreSteps.filter(([,s])=>s.finished).length;
 const estimated=report?.mode==="offline-inspection"&&report.members?(report.staged_core_bytes??Object.entries(report.members).filter(([n])=>n!=="client.caches.db").reduce((a,[,v])=>a+(v.bytes??0),0))*3:undefined;
 return <div className="shell">
  <aside><div className="brand"><div className="brand-icon">◈</div><div><b>Hydrus</b><span>DATABASE PROCESSOR</span></div></div>
   <div className="nav-label">RECOVERY TOOLS</div>
   <button className={"nav "+(mode==="offline"?"active":"")} onClick={()=>{setMode("offline");setReport(null);setError("")}} disabled={busy||installing}>Offline database</button>
   <button className={"nav "+(mode==="api"?"active":"")} onClick={()=>{setMode("api");setReport(null);setError("")}} disabled={busy||installing}>Live Client API</button>
   <div className="nav-bottom"><button className="btn" onClick={()=>setShowUpdates(true)}>{update?"↑ Preview "+update.number+" available":version?"Preview "+version:"Development build"}</button><button className="btn" onClick={()=>invoke("open_log_folder").catch(e=>setLogError(String(e)))}>Open log folder</button><small>Rust / Tauri · Portable</small></div>
  </aside>
  <main>
   {logError&&<div className="notice" role="alert">Persistent log unavailable: {logError}</div>}
   {showUpdates&&<div className="overlay" role="dialog" aria-label="Updates"><section className="card dialog stack">
    <div className="row spread"><h2>Updates &amp; changelog</h2><button className="btn" disabled={installing} onClick={()=>setShowUpdates(false)}>Close</button></div>
    <p>Installed: {version?"Preview "+version:"Development build"}</p>
    {update&&<><h3>Preview {update.number} · {bytes(update.size)}</h3><pre className="release-notes">{update.notes||"No release notes published."}</pre></>}
    {installedNotes&&<details><summary>Installed preview changelog</summary><pre className="release-notes">{installedNotes}</pre></details>}
    {update&&busy&&<p className="warn">Finish or cancel the database operation before updating.</p>}
    {update&&report&&!busy&&<p className="warn">Save any report you want to keep before restarting.</p>}
    {updateMessage&&<p role="status">{updateMessage}</p>}
    <div className="row"><button className="btn" disabled={checkingUpdate||installing} onClick={()=>checkUpdate(true)}>{checkingUpdate?"Checking…":"Check for updates"}</button>{update&&<button className="btn primary" disabled={busy||installing||checkingUpdate} onClick={applyUpdate}>{installing?"Updating…":"Update and restart"}</button>}</div>
   </section></div>}
   <header><div><h1>{mode==="offline"?"Database recovery":"Live Client API"}</h1><p className="muted">{mode==="offline"?"Inspect an offline database, then recover to a separate copy.":"Inspect a working Hydrus client through authenticated read-only requests."}</p></div><span className="badge ok">Source protected</span></header>
   {(busy||log.length>0)&&<section className="card stack"><div className="row spread"><div className="row"><h2>Progress</h2>{started!==null&&<span className="badge neutral">{elapsed(now-started)}</span>}</div>{busy?<button className="btn" onClick={()=>{record({message:"Stopping safely…"});invoke("cancel").catch(e=>setError(String(e)));}}>Cancel safely</button>:report?<button className="btn" onClick={saveReport}>Save report…</button>:null}</div>
   <div role="status" aria-live="polite" className="row"><span className={busy?"dot running":"dot"}/>{progress.message}</div>
   {operationCheck?<><div className="row spread"><small>Database check tasks finished</small><b>{checkDone} / {checkTotal}</b></div><progress aria-label="Database checks finished" max={checkTotal||1} value={checkDone}/></>:busy&&<progress max={progress.bytesTotal||progress.pagesTotal||undefined} value={progress.bytesDone??progress.pagesDone??undefined}/>}
   {Object.keys(steps).length>0&&<div className="live-steps">{Object.entries(steps).map(([name,s])=>{
    const stepStatus=!busy&&["checking","copying","queued"].includes(s.status)?"stopped":s.status;
    return <div className="live-step" key={name}><div className="row spread"><b>{name}</b><span className={"badge "+tone(stepStatus)}>{statusLabel(stepStatus,operationCheck)}</span></div><small>{s.message}</small>
    {s.completedPhases.map((phase,i)=><small key={i} title={phase.label}>{phase.label} · Took {elapsed(phase.duration)}</small>)}
    {activePhase(s.status)&&<small>{busy?"Current step: ":"Stopped after: "}{elapsed(now-s.since)}{busy&&s.status==="checking"&&s.lastActivity?" · SQLite activity "+elapsed(now-s.lastActivity)+" ago":""}</small>}
    {operationCheck&&<>
      {s.coverageBytesTotal!=null?<><progress aria-label={`${name} unique page read coverage`} max={s.coverageBytesTotal||1} value={s.coverageBytesDone??0}/><small>Pages read: {bytes(s.coverageBytesDone??0)} / {bytes(s.coverageBytesTotal)} · {percent(s.coverageBytesDone??0,s.coverageBytesTotal)}%</small></>
        : <><progress aria-label={`${name} check status`} max={1} value={stepStatus==="checking"?undefined:s.finished?1:0}/><small>{stepStatus==="checking"?"Waiting for measured coverage…":s.finished?"Check finished · read coverage unavailable":stepStatus==="queued"?"Queued":stepStatus==="deferred_rebuildable"?"Skipped · rebuildable":"Not scanned"}</small></>}
      {s.tablesTotal!=null&&s.tablesTotal>0&&<><progress aria-label={`${name} table checks completed`} max={s.tablesTotal} value={s.tablesDone??0}/><small>{s.tablesDone??0} / {s.tablesTotal} table checks finished</small></>}
    </>}
    {s.bytesTotal!=null&&<><progress max={s.bytesTotal||1} value={s.bytesDone??0}/><small>{bytes(s.bytesDone)} / {bytes(s.bytesTotal)}</small></>}
    {s.pagesTotal!=null&&<><progress max={s.pagesTotal||1} value={s.pagesDone??0}/><small>{s.pagesDone?.toLocaleString()} / {s.pagesTotal.toLocaleString()} pages</small></>}</div>
   })}</div>}
   {log.length>0&&<><div className="row spread"><h3>Live operation log</h3><button className="btn" onClick={()=>{followLog.current=true;if(logBox.current)logBox.current.scrollTop=logBox.current.scrollHeight;}}>Jump to latest</button></div><div ref={logBox} role="log" aria-label="Live operation log" className="operation-log" onScroll={e=>{const el=e.currentTarget;followLog.current=el.scrollHeight-el.scrollTop-el.clientHeight<24;}}>{log.map(l=><div className="log-line" key={l.id}><time>{new Date(l.time).toLocaleTimeString()}</time><span>{l.database&&<b>{l.database} · </b>}{l.message}{l.bytesDone!=null&&l.bytesTotal!=null?" · "+bytes(l.bytesDone)+" / "+bytes(l.bytesTotal):l.pagesTotal!=null?" · "+l.pagesDone?.toLocaleString()+" / "+l.pagesTotal.toLocaleString()+" pages":l.coverageBytesTotal!=null?" · coverage "+bytes(l.coverageBytesDone??0)+" / "+bytes(l.coverageBytesTotal):""}</span></div>)}</div><small>Last 500 on-screen messages. Rotating operation logs are saved in the portable data folder (up to 15 MiB). Read coverage counts unique full SQLite pages returned by the read-only file interface, not check completion. Index comparisons can continue after all pages have been read; no ETA is guessed. Parallel mode also counts completed tables.</small></>}
   {error&&<div role="alert" className="err">{error}</div>}{status&&<p className="ok">{status}</p>}</section>}
   {mode==="offline"?<>
    <section className="card stack"><div className="row spread"><h2>1. Inspect the database</h2><span className="badge ok">Read-only</span></div>
     <label>Source database directory</label><div className="row"><input value={source} onChange={e=>{setSource(e.target.value);setReport(null);setOffline(false)}} placeholder="Select the folder containing client.db" disabled={busy||installing}/><button className="btn" onClick={()=>browse("source")} disabled={busy||installing}>Browse…</button></div>
     <label className="check"><input type="checkbox" checked={offline} onChange={e=>setOffline(e.target.checked)} disabled={busy||installing}/> Hydrus is completely shut down for this database set.</label>
     <label className="check"><input type="checkbox" checked={full} onChange={e=>setFull(e.target.checked)} disabled={busy||installing}/> Full integrity check (slower on large databases)</label>
     {full&&<label className="check"><input type="checkbox" checked={parallelTables} onChange={e=>setParallelTables(e.target.checked)} disabled={busy||installing}/> Parallel table integrity mode (experimental)</label>}
     {full&&parallelTables?<><div className="row"><label htmlFor="table-workers">Table workers</label><select id="table-workers" value={tableWorkers} onChange={e=>setTableWorkers(Number(e.target.value))} disabled={busy||installing}><option value={2}>2</option><option value={4}>4</option><option value={8}>8</option></select><label htmlFor="cache-mib">SQLite cache budget</label><select id="cache-mib" value={cacheMib} onChange={e=>setCacheMib(Number(e.target.value))} disabled={busy||installing}>{[128,256,512,1024,2048,4096].map(m=><option key={m} value={m}>{m} MiB</option>)}</select></div><p className="muted small">One database file at a time: whole-file quick check, then individual table and index checks concurrently. This is not SQLite's native full check. Speed depends on table sizes, disk and available memory. OS cache is additional.</p></>:<><div className="row"><label htmlFor="workers">Concurrent database checks</label><select id="workers" value={workers} onChange={e=>setWorkers(Number(e.target.value))} disabled={busy||installing}><option value={1}>1 · HDD / low load</option><option value={2}>2 · Balanced SSD</option><option value={3}>3 · Fast SSD</option></select></div><p className="muted small">Runs independent files concurrently; a single SQLite integrity check is not split across cores. Three checks can be slower on a busy disk.</p></>}
     <div><button className="btn primary" disabled={!canOffline} onClick={inspect}>Inspect read-only</button></div>
     <p className="muted small">No source writes, upgrades, cache rebuilding or media movement. Files with journals or WAL need a separate staged check.</p>
    </section>
    <section className="card stack"><div className="row spread"><h2>2. Recover to a new directory</h2><span className="badge warn">Separate copy only</span></div>
     <label>New recovery directory</label><div className="row"><input value={output} onChange={e=>setOutput(e.target.value)} placeholder="A new folder on a healthy drive" disabled={busy||installing}/><button className="btn" onClick={()=>browse("output")} disabled={busy||installing}>Browse parent…</button></div>
     {estimated!=null&&<p className="small muted">Estimated free space needed: {bytes(estimated)} for core databases and sidecars. Optional exports may need additional space. The engine checks actual free space before copying.</p>}
     <label className="check"><input type="checkbox" checked={exports} onChange={e=>setExports(e.target.checked)} disabled={busy||installing}/> Export readable SHA-256 hashes, local tags and saved sessions.</label>
     <label className="check"><input type="checkbox" checked={forceSpace} onChange={e=>setForceSpace(e.target.checked)} disabled={busy||installing}/> Force anyway if estimated free space is insufficient (advanced)</label>
     {forceSpace&&<div className="notice">Only bypasses the estimate. The destination may fill up and recovery may stop incomplete. Use a destination on a healthy separate drive, not your source drive.</div>}
     <div className="notice">The engine stages core files and sidecars, salvages into a new candidate and leaves rebuildable cache files at the source. The candidate is never automatically restored.</div>
     <div><button className="btn" disabled={!canOffline||!output.trim()} onClick={()=>setConfirm(true)}>Recover to new directory</button></div>
    </section>
   </>:<section className="card stack"><h2>Connect to local Hydrus</h2><label>Client API port</label><input value={port} onChange={e=>setPort(e.target.value)} disabled={busy||installing}/><label>Client API access key</label><input type="password" value={key} onChange={e=>setKey(e.target.value)} disabled={busy||installing} placeholder="64 hexadecimal characters"/><p className="muted small">Connects only to 127.0.0.1. The key is not saved or included in reports. No downloads, imports or changes are requested.</p><div><button className="btn primary" disabled={busy||!(/^[a-fA-F0-9]{64}$/).test(key)||!Number.isInteger(Number(port))||Number(port)<1||Number(port)>65535} onClick={checkApi}>Inspect running Hydrus</button></div></section>}

   {report&&<ReportView report={report}/>}
  </main>
  {confirm&&<div className="overlay" onClick={()=>setConfirm(false)}><section role="dialog" aria-modal="true" className="card dialog stack" onClick={e=>e.stopPropagation()}><h2>Start a separate recovery?</h2><p>Keep the original backup intact. Recovery may take hours, create a large staged copy and produce incomplete data. The new destination must not already exist.</p>{forceSpace&&<p className="warn">Low-space override is enabled. This may leave incomplete output if the destination fills.</p>}<code>{output}</code><div className="row end"><button className="btn" onClick={()=>setConfirm(false)}>Cancel</button><button className="btn primary" onClick={recover}>Create recovery copy</button></div></section></div>}
 </div>
}
createRoot(document.getElementById("root")!).render(<App/>);
