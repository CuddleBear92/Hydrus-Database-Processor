use hydrus_recovery::{
    api_inventory, inspect, recover, InspectRequest, Job, RecoverRequest, Result,
};
use std::{
    io::{self, BufRead},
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
        Some("inspect")=>inspect(InspectRequest{source:arg(1)?.into(),full:args.iter().any(|a|a=="--full"),offline_confirmed:confirmed,workers:args.iter().position(|a|a=="--workers").map(|i|arg(i+1).and_then(|s|s.parse::<usize>().map_err(|e|e.to_string()))).transpose()?.unwrap_or(1),parallel_tables:args.iter().any(|a|a=="--parallel-tables"),cache_mib:args.iter().position(|a|a=="--cache-mib").map(|i|arg(i+1).and_then(|s|s.parse::<usize>().map_err(|e|e.to_string()))).transpose()?.unwrap_or(512)},&job),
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
        _=>Err("Usage: inspect <source> --offline-confirmed [--full] [--workers N] [--parallel-tables --cache-mib N] | recover <source> <new-output> --offline-confirmed [--no-export] [--force-low-space] | api --key-stdin [--port 45869]".into()),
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
