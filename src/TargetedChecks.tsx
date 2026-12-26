import React, {useEffect, useRef, useState} from "react";
import {open} from "@tauri-apps/plugin-dialog";
import {invoke} from "@tauri-apps/api/core";

export type Target = {database:string;table:string};
type Candidate = Target & {command:string;confidence:string;reason:string;autoQueue:boolean;source?:string;schema?:string};
export type Resolution = {candidates:Candidate[];unresolved:{database?:string;table:string;reason:string;evidence?:string;source?:string;schema?:string}[];unavailable:{database:string;reason:string}[];notice:string;warning:string};
type Input = {text:string}|{logPath:string};
const id=(t:Target)=>JSON.stringify([t.database,t.table]);
const checkText=(s:string)=>/^\s*(?:(?:client(?:\.master|\.mappings|\.caches)?\.db):\s*)?pragma\s+integrity_check\s*\(/i.test(s)||s.toLowerCase().includes("database disk image is malformed");
const confidence=(c:Candidate)=>c.confidence==="exact_source"?"Exact Hydrus source location":c.confidence==="possible_source"?"Possible source location · verify manually":"Pasted diagnostic command";
export default function TargetedChecks({source,offline,busy,resolve,run}:{source:string;offline:boolean;busy:boolean;resolve:(input:Input)=>Promise<Resolution|undefined>;run:(targets:Target[])=>void}){
 const [shown,setShown]=useState(false),[text,setText]=useState(""),[result,setResult]=useState<Resolution>(),[queue,setQueue]=useState<Candidate[]>([]),[message,setMessage]=useState("");
 const textarea=useRef<HTMLTextAreaElement>(null),lookupInFlight=useRef(false);
 const canInspect=!!source.trim()&&offline&&!busy;
 useEffect(()=>{setQueue([]);setResult(undefined);setMessage("")},[source,offline]);
 useEffect(()=>{if(shown)textarea.current?.focus()},[shown]);
 useEffect(()=>{
  const onPaste=(e:ClipboardEvent)=>{
   if(busy)return;
   const focused=e.target as HTMLElement|null;
   if(focused?.matches("[contenteditable=true]")||(focused instanceof HTMLTextAreaElement&&focused.value.trim()))return;
   const value=e.clipboardData?.getData("text/plain")??"";
   if(!checkText(value))return;
   e.preventDefault();setShown(true);setText(value);setResult(undefined);
   if(canInspect)void find({text:value});else setMessage("Confirm Hydrus is shut down, then find its database table.");
  };
  window.addEventListener("paste",onPaste);
  return()=>window.removeEventListener("paste",onPaste);
 },[busy,canInspect,resolve]);
 function add(c:Candidate){setQueue(previous=>previous.some(t=>id(t)===id(c))?previous:[...previous,c]);}
 async function find(input:Input){
  if(!canInspect||lookupInFlight.current)return;
  lookupInFlight.current=true;
  setMessage("");setResult(undefined);
  try {
   const found=await resolve(input);
   if(!found)return;
   setResult(found);
   setQueue(previous=>[...new Map([...previous,...found.candidates.filter(c=>c.autoQueue)].map(c=>[id(c),c])).values()]);
   const n=found.candidates.filter(c=>c.autoQueue).length;
   setMessage(n? n+" verified target(s) ready to review.":found.candidates.length?"Choose the correct table below.":"No verified automatic target. Paste a specific read-only table check if known.");
  }finally{lookupInFlight.current=false;}
 }
 async function paste(){
  setShown(true);
  try {const value=await navigator.clipboard.readText();if(value){setText(value);setResult(undefined);if(canInspect)await find({text:value});else setMessage("Confirm Hydrus is shut down, then find its database table.")}}
  catch {setMessage("Paste into the field with Ctrl+V.")}
  textarea.current?.focus();
 }
 async function chooseLog(){
  try{
   const path=await open({title:"Choose a local Hydrus log (last 2 MiB)",multiple:false,filters:[{name:"Text logs",extensions:["txt","log"]}]});
   if(typeof path==="string"){setShown(true);await find({logPath:path})}
  }catch(e){setMessage(String(e))}
 }
 return <section className="card subtle stack">
  <div className="row spread"><h3>Target a table from a traceback or command</h3><span className="badge warn">Partial check</span></div>
  <p className="small muted">Find the actual database and table from pasted Hydrus errors or <code>PRAGMA integrity_check('file_maintenance_jobs')</code>. The queue runs only the chosen tables, not the whole database.</p>
  <div className="row"><button className="btn" disabled={busy} onClick={paste}>Paste check command or traceback…</button><button className="btn" disabled={!canInspect} onClick={chooseLog}>Open local log…</button></div>
  {shown&&<>
   <label htmlFor="check-text">Paste diagnostic text (Ctrl+V)</label><textarea id="check-text" className="diagnostic-input" ref={textarea} value={text} disabled={busy} onChange={e=>setText(e.target.value)} rows={5} placeholder="PRAGMA integrity_check('file_maintenance_jobs') or a Hydrus traceback"/>
   <div className="row"><button className="btn" disabled={!canInspect||!text.trim()} onClick={()=>find({text})}>Find database table</button><button className="btn" disabled={busy} onClick={()=>{setShown(false);setText("");setResult(undefined);setMessage("")}}>Clear pasted text</button></div>
  </>}
  {!offline&&<small>Confirm Hydrus is fully shut down to read its schema.</small>}
  {message&&<p role="status">{message}</p>}
  {result&&<div className="stack">
   <p className="muted small">{result.notice}</p>
   {result.candidates.map(c=><div className="card stack" key={id(c)}>
    <div className="row spread"><b>{c.database} · {c.table}</b><span className={"badge "+(c.autoQueue?"ok":"warn")}>{confidence(c)}</span></div>
    <code>{c.command}</code><small>{c.reason}</small>
    {c.source&&<div><button className="btn" title={c.source} onClick={()=>invoke("open_diagnostic_link",{url:c.source}).catch(e=>setMessage(String(e)))}>Hydrus source evidence ↗</button></div>}
    {c.schema&&<div><button className="btn" title={c.schema} onClick={()=>invoke("open_diagnostic_link",{url:c.schema}).catch(e=>setMessage(String(e)))}>Database schema evidence ↗</button></div>}
    <div><button className="btn" disabled={busy||queue.some(t=>id(t)===id(c))} onClick={()=>add(c)}>{queue.some(t=>id(t)===id(c))?"Queued":"Add this specific table"}</button></div>
   </div>)}
   {result.unresolved.map((u,i)=><p key={i} className="warn">{u.database?u.database+" · ":""}{u.table}: {u.reason} {u.evidence}</p>)}
   {result.unavailable.map(u=><p key={u.database} className="warn">{u.database}: {u.reason}</p>)}
  </div>}
  {queue.length>0&&<>
   <h3>Queued table checks ({queue.length})</h3>
   <div className="table">{queue.map(c=><div className="db-row diagnostic-queue" key={id(c)}><div><b>{c.database} · {c.table}</b><small>{c.command}</small></div><button className="btn" disabled={busy} onClick={()=>setQueue(old=>old.filter(t=>id(t)!==id(c)))}>Remove</button></div>)}</div>
   <p className="notice">A partial check does not certify the full database or establish the cause of a malformed error. The original remains read-only.</p>
   <div className="row"><button className="btn primary" disabled={!canInspect} onClick={()=>run(queue.map(({database,table})=>({database,table})))}>Run queued table checks</button><button className="btn" disabled={busy} onClick={()=>setQueue([])}>Clear queue</button></div>
  </>}
 </section>
}
