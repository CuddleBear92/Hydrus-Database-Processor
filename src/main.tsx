import React, { useEffect, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open, save } from "@tauri-apps/plugin-dialog";
import { reportFilename, type ReportIdentity } from "./report";
import "./styles.css";
import TargetedChecks,{type Resolution,type Target} from "./TargetedChecks";

type Member = { database?:string; table?:string; command?:string; implementation_sql?:string; elapsed_ms?:number; integrity_elapsed_ms?:number; metadata_elapsed_ms?:number; coverage_bytes_done?:number; coverage_bytes_total?:number; status?: string; bytes?: number; sidecars?: string[]; integrity?: string[]; counts?: Record<string,number|null>; hydrus_version?: number; metadata_error?: string; error?: string; method?: string; services?: {id:number,type:number,name:string}[]; storage_roots?: {location:string,status:string}[]; saved_search_session_records?: Record<string,Record<string,number>|null>; metadata?: Member; };
type Report = ReportIdentity & { selected_databases?:string[]; command?:string; operation_name?:string; operation_started_unix_ms?:number; operation_elapsed_ms?:number; operation_phases?:{elapsed_ms:number;database?:string;status?:string;label:string}[]; operation_phases_omitted?:number; mode?: string; status?: string; check?: string; warning?: string; candidate_path?:string; partial_path?:string|null; copy_verified?:boolean; reindex_completed?:boolean; advanced_repair_enabled?:boolean; fts_rebuilt?:{table:string;content_rows:number;integrity_check:string}[]; compaction_completed?:boolean; retained_intermediate_path?:string; compact_partial_path?:string|null; advanced_skipped_reason?:string; storage_preflight?:{estimated_required_bytes:number;available_bytes:number}; source_copy_sha256?:string; members?: Record<string,Member>; files?: Record<string,Member>; source_bytes?:number; staged_core_bytes?:number; missing_required?:string[]; reference_validation?:{status:string;checks?:Record<string,number>;error?:string}; data_exports?:Record<string,{status?:string;rows?:number;unresolved?:number;skipped?:number;error?:string}>; version?:{version?:number;hydrus_version?:number}; services?: {name:string,type:number,type_pretty?:string}[]; stats?:Record<string,number>; sample_hashes?:number; sample_metadata_rows?:number; services_error?:string; stats_error?:string; pages_error?:string; sample_error?:string; current_pages?:PageNode; };
type PageNode = {name?:string;type?:number;children?:PageNode[]};
type Progress = {message:string;coverageOnly?:boolean;coverageBytesDone?:number;coverageBytesTotal?:number;tablesDone?:number;tablesTotal?:number;bytesDone?:number;bytesTotal?:number;pagesDone?:number;pagesTotal?:number;database?:string;status?:string;heartbeat?:boolean};
type LogEntry = Progress & {time:number; id:number};
type CompletedPhase = {label:string;duration:number};
type LiveStep = {message:string;phaseLabel:string;completedPhases:CompletedPhase[];finished?:boolean;coverageBytesDone?:number;coverageBytesTotal?:number;tablesDone?:number;tablesTotal?:number;status:string;since:number;lastActivity?:number;bytesDone?:number;bytesTotal?:number;pagesDone?:number;pagesTotal?:number};
const activePhase=(status?:string)=>["checking","copying","verifying","reindexing","fts_rebuilding","compacting"].includes(status??"");
function elapsed(ms:number){const seconds=Math.max(0,Math.floor(ms/1000));return [Math.floor(seconds/3600),Math.floor(seconds/60)%60,seconds%60].map(n=>String(n).padStart(2,"0")).join(":");}
type Update = {number:number;notes:string;asset:string;size:number;digest:string};
type Release = {number:number;title:string;date?:string|null;notes:string};
type Paths = {source:string;output:string};
type PathStatus = {source:string;output:string};
type UpdateStatus = {available:Update|null;releases:Release[];cached:boolean};
function ReleaseNotes({notes}:{notes:string}){
 const lines=notes.trim().split(/\r?\n/);
 // GitHub release notes use simple headings and lists. Render text as text,
 // not HTML or remote links, to avoid executable content in the WebView.
 const inline=(line:string)=>line.split(/(\*\*[^*]+\*\*)/g).map((part,i)=>part.startsWith("**")&&part.endsWith("**")?<strong key={i}>{part.slice(2,-2)}</strong>:part);
 return <div className="release-notes">{notes.trim()?lines.map((line,i)=>{
  if(!line.trim())return <div key={i} className="release-space"/>;
  const heading=/^#{1,6} +(.+)$/.exec(line), bullet=/^[-*] +(.+)$/.exec(line);
  return heading?<h3 key={i}>{inline(heading[1])}</h3>:bullet?<p key={i} className="release-bullet">• <span>{inline(bullet[1])}</span></p>:<p key={i}>{inline(line)}</p>;
 }):<p className="muted">No release notes published.</p>}</div>;
}
type Mode = "offline" | "api";
const labels:Record<string,string> = {
  partial_ok:"Partial check passed", missing_target:"Table missing · not checked", not_selected:"Not selected", ok:"SQLite check passed", sqlite_ok:"SQLite check passed", missing:"Missing required file", missing_rebuildable:"Missing rebuildable cache", deferred_rebuildable:"Rebuildable · skipped",
  queued:"Queued", copying:"Copying", verifying:"Verifying SHA-256", reindexing:"Rebuilding indexes", fts_rebuilding:"Rebuilding FTS indexes", compacting:"Compacting copy", staged:"Staged", stopped:"Stopped / incomplete", needs_staged_check:"Sidecars present · stage first", unreadable:"Unreadable", integrity_errors:"Integrity errors", failed:"Failed", checking:"Checking",
  candidate_needs_hydrus_validation:"Candidate needs Hydrus validation", candidate_has_unresolved_references:"Unresolved references", partial_salvage:"Partial salvage",
  known_checks_passed:"Known reference checks passed", issues:"Reference issues", unknown:"Unknown", connected:"Connected", unavailable:"Unavailable", access_unavailable:"API access unavailable",
  readable_rows_exported:"Readable rows exported", incomplete:"Incomplete", interrupted_or_failed:"Interrupted or failed"
};
function statusLabel(s?:string,check?:string){if(s==="ok"&&check==="quick_check")return "Quick check passed";if(s==="ok"&&check==="integrity_check")return "Full check passed";if(s==="ok"&&check==="parallel_integrity_check")return "Parallel checks passed";return labels[s??""]??s?.replaceAll("_"," ")??"Unknown";}
function tone(s?:string){return ["ok","partial_ok","sqlite_ok","known_checks_passed","connected","readable_rows_exported"].includes(s??"")?"ok":["failed","unreadable","integrity_errors","issues","missing","missing_target","incomplete","access_unavailable","unavailable","interrupted_or_failed"].includes(s??"")?"err":"warn";}
function percent(done:number,total:number){return total<=0?"0":(Math.floor(1000*Math.min(done,total)/total)/10).toLocaleString(undefined,{maximumFractionDigits:1});}
function bytes(n?:number){if(n==null)return "Unknown";if(n<1024)return n+" B";const u=["KiB","MiB","GiB","TiB"];let v=n/1024,i=0;while(v>=1024&&i<u.length-1){v/=1024;i++;}return v.toLocaleString(undefined,{maximumFractionDigits:1})+" "+u[i];}
const names:Record<string,string>={"client.db":"Library, services and saved sessions","client.master.db":"SHA-256 hashes and tag definitions","client.mappings.db":"Local tag associations","client.caches.db":"Rebuildable cache"};
function HelpLink({link,children}:{link:"sqlite"|"sqlite_recovery"|"hydrus_recovery"|"hydrus_api";children:React.ReactNode}){const [error,setError]=useState("");return <><button type="button" className="help-link" onClick={()=>invoke("open_help_link",{link}).catch(e=>setError(String(e)))}>{children} ↗</button>{error&&<small role="alert" className="err">{error}</small>}</>}
function Help({label,children}:{label:string;children:React.ReactNode}){return <details className="operation-help"><summary aria-label={label} title={label}>?</summary><div>{children}</div></details>}
function PageTree({node}:{node?:PageNode}) {return node?.name ? <li>{node.name}{node.children?.length ? <ul>{node.children.map((c,i)=><PageTree key={i} node={c}/>)}</ul>:null}</li>:null}
function MemberDetails({member}:{member:Member}){
 const d=member.metadata??member;
 return <div className="details">
  {member.command&&<code>{member.command}</code>}
  {member.implementation_sql&&<small>Executed with bound table name: <code>{member.implementation_sql}</code></small>}
  {member.elapsed_ms!=null&&<small>Took {elapsed(member.elapsed_ms)}</small>}
  {member.integrity_elapsed_ms!=null&&<small>SQLite check took {elapsed(member.integrity_elapsed_ms)}</small>}
  {member.metadata_elapsed_ms!=null&&<small>Metadata read took {elapsed(member.metadata_elapsed_ms)}</small>}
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
  {report.operation_started_unix_ms!=null&&<div className="small muted">{report.operation_name} · Started {new Date(report.operation_started_unix_ms).toLocaleString()} · {report.operation_completed_unix_ms!=null?`Completed ${new Date(report.operation_completed_unix_ms).toLocaleString()}`:""} · Took {elapsed(report.operation_elapsed_ms??0)}</div>}
  {report.warning&&<div className="notice">{report.warning}</div>}
  {report.command&&<p><code>{report.command}</code></p>}
  {report.mode==="cache-repair"&&<div className="card subtle stack">
   <h3>Isolated cache repair</h3>
   <p>Copy checksum verified: <b className={report.copy_verified?"ok":"warn"}>{report.copy_verified?"Yes":"No"}</b> · REINDEX completed: <b className={report.reindex_completed?"ok":"warn"}>{report.reindex_completed?"Yes":"No"}</b></p>
   {report.storage_preflight&&<p className="small muted">Destination storage estimate: {bytes(report.storage_preflight.estimated_required_bytes)} · available at start: {bytes(report.storage_preflight.available_bytes)}</p>}
   {report.advanced_repair_enabled&&<p>FTS indexes rebuilt: <b>{report.fts_rebuilt?.length??0}</b> · Compaction completed: <b>{report.compaction_completed?"Yes":"No"}</b></p>}
   {report.fts_rebuilt?.map(t=><p key={t.table}><code>{t.table}</code> · {t.content_rows.toLocaleString()} internal content rows preserved; FTS integrity-check passed.</p>)}
   {report.advanced_skipped_reason&&<p className="warn">{report.advanced_skipped_reason}</p>}
   {report.retained_intermediate_path&&<p className="warn">Retained intermediate (not the validated candidate): <code>{report.retained_intermediate_path}</code></p>}
   {report.compact_partial_path&&<p className="err">Do not use unvalidated compact output: <code>{report.compact_partial_path}</code></p>}
   {report.source_copy_sha256&&<details><summary>Source/copy SHA-256 before repair</summary><code>{report.source_copy_sha256}</code></details>}
   {report.candidate_path?<p className="ok">SQLite structure checked: <code>{report.candidate_path}</code>. Keep the original; separate Hydrus validation is still required.</p>:report.partial_path?<p className="err">Do not use the incomplete or invalid copy: <code>{report.partial_path}</code></p>:null}
  </div>}
  {members&&<>
   <div className="metric-grid">
    <div className="metric"><span>{report.mode==="targeted-inspection"?"Table checks":"Database files"}</span><strong>{Object.values(members).filter(m=>["ok","sqlite_ok","partial_ok"].includes(m.status??"")).length} / {report.mode==="targeted-inspection"?Object.keys(members).length:report.selected_databases?.length??3}</strong><small>{report.mode==="targeted-inspection"?"Partial table checks passed":report.selected_databases?"Selected file checks passed":"Core checks passed"}</small></div>
    <div className="metric"><span>Detected source size</span><strong>{bytes(report.source_bytes)}</strong><small>{report.mode==="cache-repair"?"Cache file only":"Including rebuildable cache"}</small></div>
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
  {!!report.operation_phases?.length&&<details><summary>Operation timeline</summary><div className="report-timeline">{report.operation_phases.map((phase,i)=><p key={i}><b>{elapsed(phase.elapsed_ms)}</b> · {phase.database?phase.database+" · ":""}{phase.label}</p>)}{!!report.operation_phases_omitted&&<small>{report.operation_phases_omitted.toLocaleString()} additional events omitted; see the rotating operation log.</small>}</div></details>}
  <details><summary>Technical JSON report</summary><pre>{JSON.stringify(report,null,2)}</pre></details>
 </section>;
}
function App(){
 const [mode,setMode]=useState<Mode>("offline"),[source,setSource]=useState(""),[output,setOutput]=useState(""),[offline,setOffline]=useState(false),[full,setFull]=useState(false),[exports,setExports]=useState(true);
 const [port,setPort]=useState("45869"),[key,setKey]=useState(""),[report,setReport]=useState<Report|null>(null),[busy,setBusy]=useState(false),[error,setError]=useState(""),[progress,setProgress]=useState<Progress>({message:"Ready"}),[confirm,setConfirm]=useState<"core"|"cache"|null>(null);
 const [status,setStatus]=useState("");
 const [operationCheck,setOperationCheck]=useState<string|undefined>();
 const [operationTotal,setOperationTotal]=useState(3);
 const [databases,setDatabases]=useState(Object.keys(names).filter(n=>n!=="client.caches.db"));
 const [workers,setWorkers]=useState(2);
 const [parallelTables,setParallelTables]=useState(false),[tableWorkers,setTableWorkers]=useState(4),[cacheMib,setCacheMib]=useState(512);
 const [forceSpace,setForceSpace]=useState(false);
 const [advancedRepair,setAdvancedRepair]=useState(false);
 const [logError,setLogError]=useState("");
 const [version,setVersion]=useState(0),[update,setUpdate]=useState<Update|null>(null),[checkingUpdate,setCheckingUpdate]=useState(false),[installing,setInstalling]=useState(false),[showUpdates,setShowUpdates]=useState(false),[updateMessage,setUpdateMessage]=useState("");
 const [releases,setReleases]=useState<Release[]>([]),[cachedReleases,setCachedReleases]=useState(false),[fromInstalled,setFromInstalled]=useState(false),[download,setDownload]=useState<{done:number;total:number}|null>(null);
 const [pathsLoaded,setPathsLoaded]=useState(false),[pathStatus,setPathStatus]=useState<PathStatus|null>(null),[pathError,setPathError]=useState("");
 const pathValues=useRef<Paths>({source:"",output:""}),pathWrites=useRef(Promise.resolve()),updateCheckInFlight=useRef(false);
 function storePath(which:keyof Paths,value:string){
  // Serialize atomic writes so fast typing cannot overwrite a newer value.
  const next={...pathValues.current,[which]:value};
  pathValues.current=next;
  setPathStatus(null);
  if(which==="source"){setSource(value);setReport(null);setOffline(false);}
  else setOutput(value);
  pathWrites.current=pathWrites.current.then(()=>invoke("save_paths",{paths:next})).then(()=>setPathError(""),e=>setPathError("Could not save portable paths: "+String(e)));
 }
 async function checkUpdate(manual=false){
  if(updateCheckInFlight.current)return;
  updateCheckInFlight.current=true;
  setCheckingUpdate(true);setUpdateMessage("");
  try{
   const result=await invoke<UpdateStatus>("check_update");
   setUpdate(result.available);setReleases(result.releases);setCachedReleases(result.cached);
   if(result.cached)setUpdateMessage("Could not reach GitHub. Showing the last downloaded changelog; check again before updating.");
   else if(manual&&!result.available)setUpdateMessage("No newer verified portable package available.");
  }
  catch(e){setUpdate(null);setCachedReleases(true);setUpdateMessage("Could not check for updates: "+String(e));}
  finally{updateCheckInFlight.current=false;setCheckingUpdate(false);}
 }
 async function applyUpdate(){
  if(!update||busy||installing||checkingUpdate||cachedReleases)return;
  setInstalling(true);setDownload(null);setUpdateMessage("Checking published package…");
  try{await pathWrites.current;await invoke("install_update",{number:update.number});}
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
    return {...old,[db]:{...coverage,finished:previous?.finished||["ok","partial_ok","sqlite_ok","integrity_errors","unreadable"].includes(stepStatus),message:p.message,status:stepStatus,phaseLabel:changed?p.message:(previous?.phaseLabel??p.message),completedPhases:completed,since:changed?time:(previous?.since??time),lastActivity:previous?.lastActivity,bytesDone:p.bytesDone??undefined,bytesTotal:p.bytesTotal??undefined,pagesDone:p.pagesDone??undefined,pagesTotal:p.pagesTotal??undefined}};
   });
  }
 }
 useEffect(()=>{
  invoke("gui_ready").catch(()=>{});
  invoke<Paths>("load_paths").then(paths=>{
   pathValues.current=paths;setSource(paths.source);setOutput(paths.output);
  }).catch(e=>setPathError("Could not read portable paths: "+String(e))).finally(()=>setPathsLoaded(true));
  invoke<number>("preview_version").then(setVersion).catch(()=>{});
  invoke<{error?:string}>("log_status").then(s=>setLogError(s.error??"")).catch(()=>{});
  // Show cached notes immediately, then do the ordinary fresh update check.
  invoke<Release[]>("load_release_history").then(history=>{
   if(history.length&&!updateCheckInFlight.current){setReleases(history);setCachedReleases(true);}
  }).catch(()=>{}).finally(()=>void checkUpdate());
  let disposed=false;const unsubs: (()=>void)[]=[];
  for(const p of [listen<{done:number;total:number}>("update-download",e=>{
   setDownload(e.payload);setUpdateMessage(e.payload.done===e.payload.total?"Verifying package and preparing restart…":"Downloading update…");
  }),listen<string>("operation-log-error",e=>setLogError(e.payload)),listen<Progress>("recovery-progress",e=>record(e.payload)),listen("recovery-close-pending",()=>record({message:"Operation still active. Close again when finished."}))])p.then(u=>disposed?u():unsubs.push(u)).catch(()=>{});
  return()=>{disposed=true;unsubs.forEach(u=>u());};
 },[]);
 useEffect(()=>{
  if(!pathsLoaded)return;
  let active=true;
  const timer=setTimeout(()=>invoke<PathStatus>("validate_paths",{paths:{source,output}}).then(status=>{if(active)setPathStatus(status);}).catch(e=>{if(active)setPathError("Could not validate selected paths: "+String(e));}),200);
  return()=>{active=false;clearTimeout(timer);};
 },[pathsLoaded,source,output]);
 useEffect(()=>{if(!busy)return;const id=setInterval(()=>setNow(Date.now()),1000);return()=>clearInterval(id)},[busy]);
 useEffect(()=>{if(followLog.current&&logBox.current)logBox.current.scrollTop=logBox.current.scrollHeight;},[log]);
 async function browse(which:"source"|"output"){
  try{
   // A removed folder must not prevent reopening the picker.
   const defaultPath=which==="source"
    ? pathStatus?.source==="ready"?source:undefined
    : pathStatus?.output==="ready"?output.match(/^.*[\\/]/)?.[0]:undefined;
   const value=await open({directory:true,multiple:false,title:which==="source"?"Select extracted Hydrus database folder":"Select parent of new recovery folder",defaultPath});
   if(typeof value==="string"){
    if(which==="source")storePath("source",value);
    else storePath("output",value.replace(/[\\/]$/,"")+(value.includes("\\")?"\\":"/")+"hydrus-recovery");
   }
  }catch(e){setError(String(e))}
 }
 async function run<T=Report>(command:string,params:Record<string,unknown>):Promise<T|undefined>{
  if(installing)return;
  setOperationCheck(command==="inspect"?(full?(parallelTables?"parallel_integrity_check":"integrity_check"):"quick_check"):command==="inspect_targets"?"table_integrity_check":undefined);
  setOperationTotal(command==="inspect"?databases.length:command==="inspect_targets"?(params.request as {targets:Target[]}).targets.length:0);
  setBusy(true);setError("");setStatus("");setReport(null);setSteps({});setLog([]);followLog.current=true;
  const start=Date.now();setStarted(start);setNow(start);record({message:"Preparing…"});setConfirm(null);
  try{const r=await invoke<T>(command,params);if(command!=="resolve_check_targets")setReport(r as unknown as Report);record({message:"Complete · Review results"});return r;}
  catch(e){setError(String(e));record({message:"Stopped · Review error and any staged output"});}
  finally{setNow(Date.now());setBusy(false)}
 }
 async function saveReport(){
  if(!report)return;
  try{const path=await save({title:"Save a new JSON report",defaultPath:reportFilename(report,version),filters:[{name:"JSON",extensions:["json"]}]});if(path){await invoke("save_report",{path,report});setStatus("Report saved.");}}
  catch(e){setError(String(e))}
 }
 const canOffline=source.trim()!==""&&offline&&pathsLoaded&&pathStatus?.source==="ready"&&!busy&&!installing;
 const inspect=()=>run("inspect",{databases,request:{source,full,offlineConfirmed:offline,workers:full&&parallelTables?tableWorkers:workers,parallelTables:full&&parallelTables,cacheMib}});
 const recover=()=>run("recover",{request:{source,output,offlineConfirmed:offline,exportMetadata:exports,allowLowSpace:forceSpace}});
 const repairCache=()=>run("repair_cache",{request:{source,output,offlineConfirmed:offline,advancedRepair}});
 const checkApi=()=>{const k=key;setKey("");void run("api_inspect",{port:Number(port),key:k});};
 const checkSteps=Object.values(steps).filter(s=>!["not_selected","deferred_rebuildable","missing_rebuildable"].includes(s.status));
 const excluded=checkSteps.filter(s=>["missing","missing_target","needs_staged_check"].includes(s.status)).length;
 const checkTotal=operationTotal-excluded;
 const checkDone=checkSteps.filter(s=>s.finished).length;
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
   {showUpdates&&<div className="overlay" role="dialog" aria-modal="true" aria-label="Updates"><section className="card dialog update-dialog stack">
    <div className="row spread"><h2>What's new</h2><button className="btn" disabled={installing} onClick={()=>setShowUpdates(false)}>Close</button></div>
    <div className="row spread update-header">
     <p>Installed: <b>{version?"Preview "+version:"Development build"}</b> {update?<span className="accent">Preview {update.number} available · {bytes(update.size)}</span>:!checkingUpdate&&!cachedReleases&&releases.length>0&&releases[0].number<=version?<span className="muted">Latest preview</span>:null}</p>
     <label className="check"><input type="checkbox" checked={fromInstalled} onChange={e=>setFromInstalled(e.target.checked)} disabled={!version}/> From installed version onward</label>
    </div>
    <div className="release-list" aria-label="Up to 50 recent published previews">
     {releases.some(r=>!fromInstalled||r.number>=version)?releases.filter(r=>!fromInstalled||r.number>=version).map(r=><article key={r.number} className={"release-card"+(r.number===version?" installed":"")}>
      <div className="row spread"><div className="row release-meta"><b>Preview {r.number}</b><span className="badge warn">preview</span>{r.number===version&&<span className="badge ok">installed</span>}{r.date&&<small>{new Date(r.date).toLocaleDateString()}</small>}</div><button className="release-link" onClick={()=>invoke("open_release",{number:r.number}).catch(e=>setUpdateMessage(String(e)))}>GitHub ↗</button></div>
      <h3>{r.title}</h3><ReleaseNotes notes={r.notes}/>
     </article>):<p className="muted">{checkingUpdate?"Loading published previews…":fromInstalled&&releases.length?"No listed previews at or above the installed version. Turn off the filter to see older releases.":"No changelog cached. Check for updates to load recent previews."}</p>}
    </div>
    {cachedReleases&&<p className="muted small">Showing offline history only. A live check is required before installing an update.</p>}
    {update&&busy&&<p className="warn">Finish or cancel the database operation before updating.</p>}
    {update&&report&&!busy&&<p className="warn">Save any report you want to keep before restarting.</p>}
    {updateMessage&&<p role="status">{updateMessage}</p>}
    {installing&&<><progress aria-label="Update download" max={download?.total} value={download?.done}/>{download&&<small>{bytes(download.done)} / {bytes(download.total)}</small>}</>}
    <div className="row"><button className="btn" disabled={checkingUpdate||installing} onClick={()=>checkUpdate(true)}>{checkingUpdate?"Checking…":"Check for updates"}</button>{update&&<button className="btn primary" disabled={busy||installing||checkingUpdate||cachedReleases} onClick={applyUpdate}>{installing?"Updating…":"Update and restart"}</button>}</div>
   </section></div>}
   <header><div><h1>{mode==="offline"?"Database recovery":"Live Client API"}</h1><p className="muted">{mode==="offline"?"Inspect an offline database, then recover to a separate copy.":"Inspect a working Hydrus client through authenticated read-only requests."}</p></div><span className="badge ok">Source protected</span></header>
   {(busy||log.length>0)&&<section className="card stack"><div className="row spread"><div className="row"><h2>Progress</h2>{started!==null&&<span className="badge neutral">{elapsed(now-started)}</span>}</div>{busy?<button className="btn" onClick={()=>{record({message:"Stopping safely…"});invoke("cancel").catch(e=>setError(String(e)));}}>Cancel safely</button>:report?<button className="btn" onClick={saveReport}>Save report…</button>:null}</div>
   <div role="status" aria-live="polite" className="row"><span className={busy?"dot running":"dot"}/>{progress.message}</div>
   {operationCheck?<><div className="row spread"><small>{operationCheck==="table_integrity_check"?"Partial table checks finished":"Database check tasks finished"}</small><b>{checkDone} / {checkTotal}</b></div><progress aria-label={operationCheck==="table_integrity_check"?"Partial table checks finished":"Database checks finished"} max={checkTotal||1} value={checkDone}/></>:busy&&<progress max={progress.bytesTotal||progress.pagesTotal||undefined} value={progress.bytesDone??progress.pagesDone??undefined}/>}
   {Object.keys(steps).length>0&&<div className="live-steps">{Object.entries(steps).map(([name,s])=>{
    const stepStatus=!busy&&(activePhase(s.status)||s.status==="queued")?"stopped":s.status;
    return <div className="live-step" key={name}><div className="row spread"><b>{name}</b><span className={"badge "+tone(stepStatus)}>{statusLabel(stepStatus,operationCheck)}</span></div><small>{s.message}</small>
    {s.completedPhases.map((phase,i)=><small key={i} title={phase.label}>{phase.label} · Took {elapsed(phase.duration)}</small>)}
    {activePhase(s.status)&&<small>{busy?"Current step: ":"Stopped after: "}{elapsed(now-s.since)}{busy&&["checking","reindexing","fts_rebuilding","compacting"].includes(s.status)&&s.lastActivity?" · SQLite activity "+elapsed(now-s.lastActivity)+" ago":""}</small>}
    {operationCheck&&<>
      {s.coverageBytesTotal!=null?<><progress aria-label={`${name} unique page read coverage`} max={s.coverageBytesTotal||1} value={s.coverageBytesDone??0}/><small>Pages read: {bytes(s.coverageBytesDone??0)} / {bytes(s.coverageBytesTotal)} · {percent(s.coverageBytesDone??0,s.coverageBytesTotal)}%</small></>
        : <><progress aria-label={`${name} check status`} max={1} value={stepStatus==="checking"?undefined:s.finished?1:0}/><small>{stepStatus==="checking"?(operationCheck==="table_integrity_check"?"Checking selected table and indexes…":"Waiting for measured coverage…"):s.finished?"Check finished · read coverage unavailable":stepStatus==="queued"?"Queued":stepStatus==="deferred_rebuildable"?"Skipped · rebuildable":"Not scanned"}</small></>}
      {s.tablesTotal!=null&&s.tablesTotal>0&&<><progress aria-label={`${name} table checks completed`} max={s.tablesTotal} value={s.tablesDone??0}/><small>{s.tablesDone??0} / {s.tablesTotal} table checks finished</small></>}
    </>}
    {s.bytesTotal!=null&&<><progress max={s.bytesTotal||1} value={s.bytesDone??0}/><small>{bytes(s.bytesDone)} / {bytes(s.bytesTotal)}</small></>}
    {s.pagesTotal!=null&&<><progress max={s.pagesTotal||1} value={s.pagesDone??0}/><small>{s.pagesDone?.toLocaleString()} / {s.pagesTotal.toLocaleString()} pages</small></>}</div>
   })}</div>}
   {log.length>0&&<><div className="row spread"><h3>Live operation log</h3><button className="btn" onClick={()=>{followLog.current=true;if(logBox.current)logBox.current.scrollTop=logBox.current.scrollHeight;}}>Jump to latest</button></div><div ref={logBox} role="log" aria-label="Live operation log" className="operation-log" onScroll={e=>{const el=e.currentTarget;followLog.current=el.scrollHeight-el.scrollTop-el.clientHeight<24;}}>{log.map(l=><div className="log-line" key={l.id}><time>{new Date(l.time).toLocaleTimeString()}</time><span>{l.database&&<b>{l.database} · </b>}{l.message}{l.bytesDone!=null&&l.bytesTotal!=null?" · "+bytes(l.bytesDone)+" / "+bytes(l.bytesTotal):l.pagesTotal!=null?" · "+l.pagesDone?.toLocaleString()+" / "+l.pagesTotal.toLocaleString()+" pages":l.coverageBytesTotal!=null?" · coverage "+bytes(l.coverageBytesDone??0)+" / "+bytes(l.coverageBytesTotal):""}</span></div>)}</div><small>Last 500 on-screen messages. Rotating operation logs are saved in the portable data folder (up to 15 MiB). Read coverage counts unique full SQLite pages returned by the read-only file interface, not check completion. Index comparisons can continue after all pages have been read; no ETA is guessed. Parallel mode also counts completed tables.</small></>}
   {error&&<div role="alert" className="err">{error}</div>}{status&&<p className="ok">{status}</p>}</section>}
   {mode==="offline"?<>
    <section className="card stack"><div className="row spread"><div className="row"><h2>1. Inspect the database (PRAGMA)</h2><Help label="About SQLite inspection"><p>Quick check omits some expensive index and UNIQUE consistency checks. Full integrity checks SQLite structure but cannot establish Hydrus usability or cross-file logical consistency. Inspection also reads schema and selected metadata, then verifies the source file inventory is unchanged.</p><p>Sidecar-free checks are read-only. WAL or journal files need a staged check. Page-read coverage is not a reliable estimate of remaining work.</p><p><HelpLink link="sqlite">SQLite integrity documentation</HelpLink></p></Help></div><span className="badge ok">Read-only</span></div>
     <label>Source database directory</label><div className="row"><input value={source} onChange={e=>storePath("source",e.target.value)} placeholder="Select the folder containing client.db" disabled={busy||installing||!pathsLoaded}/><button className="btn" onClick={()=>browse("source")} disabled={busy||installing||!pathsLoaded}>Browse…</button>{source&&<button className="btn" onClick={()=>storePath("source","")} disabled={busy||installing||!pathsLoaded}>Clear</button>}</div>
     {pathStatus?.source==="missing"&&<p className="warn small">Saved source path is missing or inaccessible. Browse or type the current path.</p>}
     {pathStatus?.source==="not_directory"&&<p className="warn small">Select the database folder, not an individual file or archive.</p>}
     {pathError&&<p role="alert" className="warn small">{pathError}</p>}
     <label className="check"><input type="checkbox" checked={offline} onChange={e=>setOffline(e.target.checked)} disabled={busy||installing}/> Hydrus is completely shut down for this database set.</label>
     <details open><summary>Database files to inspect ({databases.length}/4)</summary><div className="stack">{Object.entries(names).map(([name,description])=><label className="check" key={name}><input type="checkbox" checked={databases.includes(name)} onChange={e=>setDatabases(old=>e.target.checked?[...old,name]:old.filter(n=>n!==name))} disabled={busy||installing}/><b>{name}</b> · {description}</label>)}<small>Rebuildable cache is skipped by default. Select it alone to inspect only that file; core recovery still excludes it. Use Repair cache copy below to rebuild its indexes.</small><div className="row"><button className="btn" disabled={busy||installing} onClick={()=>setDatabases(Object.keys(names).filter(n=>n!=="client.caches.db"))}>Core only</button><button className="btn" disabled={busy||installing} onClick={()=>setDatabases(["client.caches.db"])}>Cache only</button><button className="btn" disabled={busy||installing} onClick={()=>setDatabases(Object.keys(names))}>All four</button></div></div></details>
     <label className="check"><input type="checkbox" checked={full} onChange={e=>setFull(e.target.checked)} disabled={busy||installing}/> Full integrity check (PRAGMA integrity_check; slower on large databases)</label>
     {!full&&<p className="small muted">Selected: Quick check (<code>PRAGMA quick_check(50)</code>) · default</p>}
     {full&&!parallelTables&&<p className="small muted">Selected: Full integrity check (<code>PRAGMA integrity_check(50)</code>)</p>}
     {full&&<label className="check"><input type="checkbox" checked={parallelTables} onChange={e=>setParallelTables(e.target.checked)} disabled={busy||installing}/> Parallel table integrity mode (experimental)</label>}
     {full&&parallelTables?<><div className="row"><label htmlFor="table-workers">Table workers</label><select id="table-workers" value={tableWorkers} onChange={e=>setTableWorkers(Number(e.target.value))} disabled={busy||installing}><option value={2}>2</option><option value={4}>4</option><option value={8}>8</option></select><label htmlFor="cache-mib">SQLite cache budget</label><select id="cache-mib" value={cacheMib} onChange={e=>setCacheMib(Number(e.target.value))} disabled={busy||installing}>{[128,256,512,1024,2048,4096].map(m=><option key={m} value={m}>{m} MiB</option>)}</select></div><p className="muted small">One database file at a time: whole-file PRAGMA quick_check(50), then per-table PRAGMA integrity_check via a bound table name. This is not SQLite's native full check. Speed depends on table sizes, disk and available memory. OS cache is additional.</p></>:<><div className="row"><label htmlFor="workers">Concurrent database checks</label><select id="workers" value={workers} onChange={e=>setWorkers(Number(e.target.value))} disabled={busy||installing}><option value={1}>1 · HDD / low load</option><option value={2}>2 · Balanced SSD</option><option value={3}>3 · Fast SSD</option></select></div><p className="muted small">Runs independent files concurrently; a single SQLite integrity check is not split across cores. Three checks can be slower on a busy disk.</p></>}
     <div><button className="btn primary" disabled={!canOffline||databases.length===0} onClick={inspect}>Inspect read-only (PRAGMA)</button></div>
     <p className="muted small">No source writes, upgrades, cache rebuilding or media movement. Files with journals or WAL need a separate staged check.</p>
     <TargetedChecks source={source} offline={offline&&pathStatus?.source==="ready"} busy={busy||installing} resolve={input=>run<Resolution>("resolve_check_targets",{request:{source,offlineConfirmed:offline,...input}})} run={targets=>void run("inspect_targets",{request:{source,offlineConfirmed:offline,targets}})}/>
    </section>
    <section className="card stack"><div className="row spread"><div className="row"><h2>2. Recover to a new directory</h2><Help label="About copy-first recovery"><p>Stage the three core databases and their sidecars, then run integrity checks on the staged files. Readable databases use the SQLite backup API; damaged databases use <code>sqlite3 .recover --ignore-freelist</code>. Validate the new candidate with <code>PRAGMA integrity_check(50)</code> and known cross-file reference queries. Hydrus must remain stopped.</p><p>Optional SELECT-based exports preserve readable SHA-256 hashes, current/deleted local tags, and raw saved-session and favorite-search bytes. They are not an imported or bootable library; IDs may require remapping. Cache files and media are not copied.</p><p><HelpLink link="sqlite_recovery">SQLite recovery</HelpLink> · <HelpLink link="hydrus_recovery">Hydrus recovery guide</HelpLink></p></Help></div><span className="badge warn">Separate copy only</span></div>
     <label>New recovery directory</label><div className="row"><input value={output} onChange={e=>storePath("output",e.target.value)} placeholder="A new folder on a healthy drive" disabled={busy||installing||!pathsLoaded}/><button className="btn" onClick={()=>browse("output")} disabled={busy||installing||!pathsLoaded}>Browse parent…</button>{output&&<button className="btn" onClick={()=>storePath("output","")} disabled={busy||installing||!pathsLoaded}>Clear</button>}</div>
     {pathStatus?.output==="missing_parent"&&<p className="warn small">Destination parent is missing or inaccessible. Select an existing parent folder.</p>}
     {pathStatus?.output==="exists"&&<p className="warn small">This destination already exists. Choose a new recovery directory to protect existing files.</p>}
     {estimated!=null&&<p className="small muted">Estimated free space needed: {bytes(estimated)} for core databases and sidecars. Optional exports may need additional space. The engine checks actual free space before copying.</p>}
     <label className="check"><input type="checkbox" checked={exports} onChange={e=>setExports(e.target.checked)} disabled={busy||installing}/> Export readable metadata (SELECT → CSV / JSONL): SHA-256, local tags and saved sessions.</label>
     <label className="check"><input type="checkbox" checked={forceSpace} onChange={e=>setForceSpace(e.target.checked)} disabled={busy||installing}/> Force anyway if estimated free space is insufficient (advanced)</label>
     {forceSpace&&<div className="notice">Only bypasses the estimate. The destination may fill up and recovery may stop incomplete. Use a destination on a healthy separate drive, not your source drive.</div>}
     <div className="notice">Stages core files and sidecars, copies healthy members (SQLite backup API), salvages damaged ones (sqlite3 .recover) and checks the new candidate. Rebuildable caches remain at the source. The candidate is never automatically restored; Hydrus validation is still required.</div>
     <div><button className="btn" disabled={!canOffline||pathStatus?.output!=="ready"} onClick={()=>setConfirm("core")}>Recover to new directory</button></div>
    </section>
    <section className="card stack"><div className="row spread"><div className="row"><h2>3. Repair cache copy (REINDEX)</h2><Help label="About isolated cache repair"><p>Only copies client.caches.db, verifies its SHA-256 against the original, rebuilds indexes on the isolated copy, and runs SQLite's native full integrity check. With optional advanced repair enabled, only recognized internal-content FTS3/4 index errors and unused-page errors are eligible for further repair. Other corruption remains unrepairable; no cache regeneration or replacement is attempted.</p><p>Requires all Hydrus databases shut down, no WAL/journal/SHM files, a new destination outside the source and sufficient space for the cache, rollback journal and SQLite sort scratch.</p></Help></div><span className="badge warn">Separate copy only</span></div>
     <p className="muted small">Uses the source and new destination above. No core databases, metadata exports or media are copied. The low-space override does not apply to cache repair.</p>
     <div className="notice">A verified copy is written first; REINDEX changes that copy only. A full integrity error leaves an incomplete copy, not a usable candidate. Even a clean SQLite check requires separate Hydrus validation.</div>
     <label className="check"><input type="checkbox" checked={advancedRepair} onChange={e=>setAdvancedRepair(e.target.checked)} disabled={busy||installing}/> Attempt recognized FTS index repairs and unused-page compaction if REINDEX is insufficient</label>{advancedRepair&&<p className="small muted">Estimated four cache sizes plus 64 MiB at start. The engine rechecks storage before the extra stage. A compact candidate is separate from the retained intermediate cache copy.</p>}<div><button className="btn primary" disabled={!canOffline||pathStatus?.output!=="ready"} onClick={()=>setConfirm("cache")}>Repair cache copy</button></div>
    </section>
   </>:<section className="card stack"><div className="row"><h2>Connect to local Hydrus (GET requests)</h2><Help label="About the Client API"><p>Available now: authenticated read-only inventory of a running local client. Requests depend on key permissions.</p><p>Endpoints: <code>GET /api_version</code>, <code>GET /verify_access_key</code>, <code>GET /get_services</code>, <code>GET /manage_database/mr_bones</code>, <code>GET /manage_pages/get_pages</code>, <code>GET /get_files/search_files</code>, and <code>GET /get_files/file_metadata</code> (up to ten sampled files).</p><p>Offline DB files are needed for recovery, saved session history and favorite-search exports. Live writes, repairs or imports are not implemented.</p><p><HelpLink link="hydrus_api">Hydrus Client API</HelpLink></p></Help></div><label>Client API port</label><input value={port} onChange={e=>setPort(e.target.value)} disabled={busy||installing}/><label>Client API access key</label><input type="password" value={key} onChange={e=>setKey(e.target.value)} disabled={busy||installing} placeholder="64 hexadecimal characters"/><p className="muted small">Connects only to 127.0.0.1. The key is not saved or included in reports. No downloads, imports or changes are requested.</p><div><button className="btn primary" disabled={busy||installing||!(/^[a-fA-F0-9]{64}$/).test(key)||!Number.isInteger(Number(port))||Number(port)<1||Number(port)>65535} onClick={checkApi}>Inspect running Hydrus (GET)</button></div></section>}

   <details className="card"><summary>Offline database vs Live Client API</summary><div className="capability-grid"><div><h3>Offline · Hydrus stopped</h3><p><span className="ok">Available:</span> read-only SQLite checks, schema/counts, core recovery and cache index repair to separate copies, exports of readable hashes, local tags, raw sessions and favorites.</p><p><span className="warn">Not available:</span> automatic restore, cache regeneration, database merge and proof of Hydrus usability.</p></div><div><h3>Live API · Hydrus running</h3><p><span className="ok">Available:</span> version, services, counts, open pages, sample metadata (with permissions).</p><p><span className="warn">Not available:</span> SQLite structural checks, repair, live import/write or restoration of saved sessions and favorites.</p></div></div></details>
   {report&&<ReportView report={report}/>}
  </main>
  {confirm&&<div className="overlay" onClick={()=>setConfirm(null)}><section role="dialog" aria-modal="true" className="card dialog stack" onClick={e=>e.stopPropagation()}><h2>{confirm==="cache"?"Repair a separate cache copy?":"Start a separate recovery?"}</h2><p>{confirm==="cache"?"Keep Hydrus stopped and the original cache intact. Only client.caches.db is copied, verified, reindexed, and fully checked. The initial estimate is three cache sizes plus 64 MiB, or four with advanced repair enabled. Further FTS/compaction stages recheck free space. The new destination must not already exist. This may take hours.":"Keep the original backup intact. Recovery may take hours, create a large staged copy and produce incomplete data. The new destination must not already exist."}</p>{confirm==="core"&&forceSpace&&<p className="warn">Low-space override is enabled. This may leave incomplete output if the destination fills.</p>}<code>{output}</code><div className="row end"><button className="btn" onClick={()=>setConfirm(null)}>Cancel</button><button className="btn primary" onClick={confirm==="cache"?repairCache:recover}>{confirm==="cache"?"Repair verified cache copy":"Create recovery copy"}</button></div></section></div>}
 </div>
}
createRoot(document.getElementById("root")!).render(<App/>);
