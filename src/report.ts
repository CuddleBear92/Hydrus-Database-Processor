/** Report names describe the completed operation without embedding machine paths. */
export type ReportIdentity = {
 mode?: string;
 processor_preview?: number;
 operation_completed_unix_ms?: number;
 members?: Record<string,{hydrus_version?:number; metadata?:{hydrus_version?:number}}>;
 files?: Record<string,{hydrus_version?:number; metadata?:{hydrus_version?:number}}>;
 staged_inspection?: {members?: Record<string,{hydrus_version?:number}>};
 version?: {hydrus_version?:number};
};
export function reportFilename(report:ReportIdentity, preview:number, fallbackTime=Date.now()) {
 const hydrus = report.members?.["client.db"]?.hydrus_version ?? report.files?.["client.db"]?.metadata?.hydrus_version ?? report.staged_inspection?.members?.["client.db"]?.hydrus_version ?? report.version?.hydrus_version;
 const version=report.processor_preview??preview;
 const stamp=new Date(report.operation_completed_unix_ms??fallbackTime).toISOString().replaceAll(":", "").replace(".","-");
 const kind=report.mode==="offline-inspection"?"inspection":report.mode==="targeted-inspection"?"targeted-inspection":report.mode==="client_api"?"api-inventory":report.mode==="recovery"?"recovery":report.mode==="cache-repair"?"cache-repair":"report";
 return `hydrus-${kind}-${version>0?`preview${version}`:"development"}${typeof hydrus==="number"&&Number.isInteger(hydrus)&&hydrus>0?`-hydrus-v${hydrus}`:""}-${stamp}.json`;
}
