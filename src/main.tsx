import React, { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open, save } from "@tauri-apps/plugin-dialog";
import "./styles.css";

type Member = { status?: string; bytes?: number; sidecars?: string[]; integrity?: string[]; counts?: Record<string,number|null>; hydrus_version?: number; metadata_error?: string; error?: string; method?: string; services?: {id:number,type:number,name:string}[]; storage_roots?: {location:string,status:string}[]; saved_search_session_records?: Record<string,Record<string,number>|null>; metadata?: Member; };
type Report = { mode?: string; status?: string; check?: string; warning?: string; members?: Record<string,Member>; files?: Record<string,Member>; source_bytes?:number; staged_core_bytes?:number; missing_required?:string[]; reference_validation?:{status:string;checks?:Record<string,number>;error?:string}; data_exports?:Record<string,{status?:string;rows?:number;unresolved?:number;skipped?:number;error?:string}>; version?:{version?:number;hydrus_version?:number}; services?: {name:string,type:number,type_pretty?:string}[]; stats?:Record<string,number>; sample_hashes?:number; sample_metadata_rows?:number; services_error?:string; stats_error?:string; pages_error?:string; sample_error?:string; current_pages?:PageNode; };
type PageNode = {name?:string;type?:number;children?:PageNode[]};
type Progress = {message:string;bytesDone?:number;bytesTotal?:number};
type Mode = "offline" | "api";
const labels:Record<string,string> = {
  ok:"SQLite check passed", sqlite_ok:"SQLite check passed", missing:"Missing required file", missing_rebuildable:"Missing rebuildable cache", deferred_rebuildable:"Rebuildable · skipped",
  needs_staged_check:"Sidecars present · stage first", unreadable:"Unreadable", integrity_errors:"Integrity errors", failed:"Failed", checking:"Checking",
  candidate_needs_hydrus_validation:"Candidate needs Hydrus validation", candidate_has_unresolved_references:"Unresolved references", partial_salvage:"Partial salvage",
  known_checks_passed:"Known reference checks passed", issues:"Reference issues", unknown:"Unknown", connected:"Connected", unavailable:"Unavailable", access_unavailable:"API access unavailable",
  readable_rows_exported:"Readable rows exported", incomplete:"Incomplete", interrupted_or_failed:"Interrupted or failed"
};
function statusLabel(s?:string){return labels[s??""]??s?.replaceAll("_"," ")??"Unknown";}
function tone(s?:string){return ["ok","sqlite_ok","known_checks_passed","connected","readable_rows_exported"].includes(s??"")?"ok":["failed","unreadable","integrity_errors","issues","missing","incomplete","access_unavailable","unavailable","interrupted_or_failed"].includes(s??"")?"err":"warn";}
function bytes(n?:number){if(n==null)return "Unknown";if(n<1024)return n+" B";const u=["KiB","MiB","GiB","TiB"];let v=n/1024,i=0;while(v>=1024&&i<u.length-1){v/=1024;i++;}return v.toLocaleString(undefined,{maximumFractionDigits:1})+" "+u[i];}
const names:Record<string,string>={"client.db":"Library, services and saved sessions","client.master.db":"SHA-256 hashes and tag definitions","client.mappings.db":"Local tag associations","client.caches.db":"Rebuildable cache"};
function PageTree({node}:{node?:PageNode}) {return node?.name ? <li>{node.name}{node.children?.length ? <ul>{node.children.map((c,i)=><PageTree key={i} node={c}/>)}</ul>:null}</li>:null}
function MemberDetails({member}:{member:Member}){
 const d=member.metadata??member;
 return <div className="details">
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
   <div className="table">{Object.entries(members).map(([name,m])=><details className="db-row" key={name}><summary><div><b>{name}</b><small>{names[name]??""}</small></div><div><small>{bytes(m.bytes)}</small><span className={"badge "+tone(m.status)}>{statusLabel(m.status)}</span></div></summary><MemberDetails member={m}/></details>)}</div>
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
 useEffect(()=>{
  invoke("gui_ready").catch(()=>{});
  let disposed=false;const unsubs: (()=>void)[]=[];
  for(const p of [listen<Progress>("recovery-progress",e=>setProgress(e.payload)),listen("recovery-close-pending",()=>setProgress({message:"Stopping safely… close again when finished."}))])p.then(u=>disposed?u():unsubs.push(u)).catch(()=>{});
  return()=>{disposed=true;unsubs.forEach(u=>u());};
 },[]);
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
  setBusy(true);setError("");setStatus("");setReport(null);setProgress({message:"Preparing…"});setConfirm(false);
  try{const r=await invoke<Report>(command,params);setReport(r);setProgress({message:"Complete · Review results"});}
  catch(e){setError(String(e));setProgress({message:"Stopped · Review error and any staged output"});}
  finally{setBusy(false)}
 }
 async function saveReport(){
  if(!report)return;
  try{const path=await save({title:"Save a new JSON report",defaultPath:"hydrus-report.json",filters:[{name:"JSON",extensions:["json"]}]});if(path){await invoke("save_report",{path,report});setStatus("Report saved.");}}
  catch(e){setError(String(e))}
 }
 const canOffline=source.trim()!==""&&offline&&!busy;
 const inspect=()=>run("inspect",{request:{source,full,offlineConfirmed:offline}});
 const recover=()=>run("recover",{request:{source,output,offlineConfirmed:offline,exportMetadata:exports}});
 const checkApi=()=>{const k=key;setKey("");void run("api_inspect",{port:Number(port),key:k});};
 const estimated=report?.mode==="offline-inspection"&&report.members?Object.entries(report.members).filter(([n])=>n!=="client.caches.db").reduce((a,[,v])=>a+(v.bytes??0),0)*3:undefined;
 return <div className="shell">
  <aside><div className="brand"><div className="brand-icon">◈</div><div><b>Hydrus</b><span>DATABASE PROCESSOR</span></div></div>
   <div className="nav-label">RECOVERY TOOLS</div>
   <button className={"nav "+(mode==="offline"?"active":"")} onClick={()=>{setMode("offline");setReport(null);setError("")}} disabled={busy}>Offline database</button>
   <button className={"nav "+(mode==="api"?"active":"")} onClick={()=>{setMode("api");setReport(null);setError("")}} disabled={busy}>Live Client API</button>
   <div className="nav-bottom"><span className="badge warn">Preview 0.2</span><small>Rust / Tauri · Local only</small></div>
  </aside>
  <main>
   <header><div><h1>{mode==="offline"?"Database recovery":"Live Client API"}</h1><p className="muted">{mode==="offline"?"Inspect an offline database, then recover to a separate copy.":"Inspect a working Hydrus client through authenticated read-only requests."}</p></div><span className="badge ok">Source protected</span></header>
   {mode==="offline"?<>
    <section className="card stack"><div className="row spread"><h2>1. Inspect the database</h2><span className="badge ok">Read-only</span></div>
     <label>Source database directory</label><div className="row"><input value={source} onChange={e=>{setSource(e.target.value);setReport(null);setOffline(false)}} placeholder="Select the folder containing client.db" disabled={busy}/><button className="btn" onClick={()=>browse("source")} disabled={busy}>Browse…</button></div>
     <label className="check"><input type="checkbox" checked={offline} onChange={e=>setOffline(e.target.checked)} disabled={busy}/> Hydrus is completely shut down for this database set.</label>
     <label className="check"><input type="checkbox" checked={full} onChange={e=>setFull(e.target.checked)} disabled={busy}/> Full integrity check (slower on large databases)</label>
     <div><button className="btn primary" disabled={!canOffline} onClick={inspect}>Inspect read-only</button></div>
     <p className="muted small">No source writes, upgrades, cache rebuilding or media movement. Files with journals or WAL need a separate staged check.</p>
    </section>
    <section className="card stack"><div className="row spread"><h2>2. Recover to a new directory</h2><span className="badge warn">Separate copy only</span></div>
     <label>New recovery directory</label><div className="row"><input value={output} onChange={e=>setOutput(e.target.value)} placeholder="A new folder on a healthy drive" disabled={busy}/><button className="btn" onClick={()=>browse("output")} disabled={busy}>Browse parent…</button></div>
     {estimated!=null&&<p className="small muted">Minimum rough core estimate: {bytes(estimated)} plus sidecars and optional exports. The engine checks actual free space before copying.</p>}
     <label className="check"><input type="checkbox" checked={exports} onChange={e=>setExports(e.target.checked)} disabled={busy}/> Export readable SHA-256 hashes, local tags and saved sessions.</label>
     <div className="notice">The engine stages core files and sidecars, salvages into a new candidate and leaves rebuildable cache files at the source. The candidate is never automatically restored.</div>
     <div><button className="btn" disabled={!canOffline||!output.trim()} onClick={()=>setConfirm(true)}>Recover to new directory</button></div>
    </section>
   </>:<section className="card stack"><h2>Connect to local Hydrus</h2><label>Client API port</label><input value={port} onChange={e=>setPort(e.target.value)} disabled={busy}/><label>Client API access key</label><input type="password" value={key} onChange={e=>setKey(e.target.value)} disabled={busy} placeholder="64 hexadecimal characters"/><p className="muted small">Connects only to 127.0.0.1. The key is not saved or included in reports. No downloads, imports or changes are requested.</p><div><button className="btn primary" disabled={busy||!(/^[a-fA-F0-9]{64}$/).test(key)||!Number.isInteger(Number(port))||Number(port)<1||Number(port)>65535} onClick={checkApi}>Inspect running Hydrus</button></div></section>}
   <section className="card stack"><div className="row spread"><h2>Progress</h2>{busy?<button className="btn" onClick={()=>{setProgress({message:"Stopping safely…"});invoke("cancel").catch(e=>setError(String(e)));}}>Cancel safely</button>:report?<button className="btn" onClick={saveReport}>Save report…</button>:null}</div><div role="status" aria-live="polite" className="row"><span className={busy?"dot running":"dot"}/>{progress.message}</div>{busy&&<progress max={progress.bytesTotal||undefined} value={progress.bytesDone??undefined}/>} {error&&<div role="alert" className="err">{error}</div>}{status&&<p className="ok">{status}</p>}</section>
   {report&&<ReportView report={report}/>}
  </main>
  {confirm&&<div className="overlay" onClick={()=>setConfirm(false)}><section role="dialog" aria-modal="true" className="card dialog stack" onClick={e=>e.stopPropagation()}><h2>Start a separate recovery?</h2><p>Keep the original backup intact. Recovery may take hours, create a large staged copy and produce incomplete data. The new destination must not already exist.</p><code>{output}</code><div className="row end"><button className="btn" onClick={()=>setConfirm(false)}>Cancel</button><button className="btn primary" onClick={recover}>Create recovery copy</button></div></section></div>}
 </div>
}
createRoot(document.getElementById("root")!).render(<App/>);
