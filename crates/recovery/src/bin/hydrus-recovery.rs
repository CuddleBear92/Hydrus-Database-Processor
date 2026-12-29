use hydrus_recovery::{
    api_inventory, inspect, inspect_selected, inspect_targets, recover, repair_cache, resolve_check_targets,
    CacheRepairRequest, InspectRequest, Job, RecoverRequest, ResolveRequest, Result, TargetRequest,
};
use std::{
    io::{self, BufRead, Read},
    path::PathBuf,
    sync::{atomic::AtomicBool, Arc},
};
fn run() -> Result<serde_json::Value> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let job = Job::new(Arc::new(AtomicBool::new(false)), |p| {
        eprintln!("{}", p.message)
    });
    let arg = |i: usize| {
        args.get(i)
            .cloned()
            .ok_or_else(|| format!("Missing argument {i}"))
    };
    let confirmed = args.iter().any(|a| a == "--offline-confirmed");
    match args.first().map(String::as_str){
        Some("inspect")=>{
            let request=InspectRequest{source:arg(1)?.into(),full:args.iter().any(|a|a=="--full"),offline_confirmed:confirmed,workers:args.iter().position(|a|a=="--workers").map(|i|arg(i+1).and_then(|s|s.parse::<usize>().map_err(|e|e.to_string()))).transpose()?.unwrap_or(1),parallel_tables:args.iter().any(|a|a=="--parallel-tables"),cache_mib:args.iter().position(|a|a=="--cache-mib").map(|i|arg(i+1).and_then(|s|s.parse::<usize>().map_err(|e|e.to_string()))).transpose()?.unwrap_or(512)};
            let databases=args.iter().enumerate().filter(|(_,v)|v.as_str()=="--database").map(|(i,_)|arg(i+1)).collect::<std::result::Result<Vec<_>,_>>()?;
            if databases.is_empty() {inspect(request,&job)}else{inspect_selected(request,databases,&job)}
        },
        Some("resolve-check")=>{
            let mut text=String::new();io::stdin().lock().take(2*1024*1024+1).read_to_string(&mut text)?;
            resolve_check_targets(ResolveRequest{source:arg(1)?.into(),offline_confirmed:confirmed,text:Some(text),log_path:None},&job)
        },
        Some("inspect-targets")=>{
            // JSON list of database/table pairs via stdin, no SQL execution.
            let mut text=String::new();io::stdin().lock().take(2*1024*1024+1).read_to_string(&mut text)?;
            let targets=serde_json::from_str(&text)?;
            inspect_targets(TargetRequest{source:arg(1)?.into(),offline_confirmed:confirmed,targets},&job)
        },
        Some("repair-cache")=>repair_cache(CacheRepairRequest{source:arg(1)?.into(),output:arg(2)?.into(),offline_confirmed:confirmed,advanced_repair:args.iter().any(|a|a=="--advanced-repair")},&job),
        Some("recover")=>{
            let tool=std::env::var_os("HYDRUS_SQLITE_TOOL").map(PathBuf::from).ok_or("Set HYDRUS_SQLITE_TOOL to the official SQLite recovery executable")?;
            recover(RecoverRequest{source:arg(1)?.into(),output:arg(2)?.into(),offline_confirmed:confirmed,export_metadata:!args.iter().any(|a|a=="--no-export"),allow_low_space:args.iter().any(|a|a=="--force-low-space")},&tool,&job)
        },
        Some("api")=>{
            if !args.iter().any(|a|a=="--key-stdin"){return Err("Pass --key-stdin (never put an API key in command arguments).".into())}
            let port=args.iter().position(|a|a=="--port").map(|i|arg(i+1).and_then(|s|s.parse::<u16>().map_err(|e|e.to_string()))).transpose()?.unwrap_or(45869);
            let mut key=String::new();io::stdin().lock().read_line(&mut key)?;
            api_inventory(port,key.trim(),&job)
        },
        _=>Err("Usage: inspect <source> --offline-confirmed [--full] [--workers N] [--parallel-tables --cache-mib N] [--database FILE (repeatable)] | resolve-check <source> --offline-confirmed (diagnostic via stdin) | inspect-targets <source> --offline-confirmed (JSON targets via stdin) | repair-cache <source> <new-output> --offline-confirmed [--advanced-repair] | recover <source> <new-output> --offline-confirmed [--no-export] [--force-low-space] | api --key-stdin [--port 45869]".into()),
    }
}
fn main() {
    match run() {
        Ok(report) => println!("{}", report),
        Err(e) => {
            println!(
                "{}",
                serde_json::json!({"status":"failed","error":e.to_string()})
            );
            std::process::exit(1)
        }
    }
}
