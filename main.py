"""Desktop and JSON/CLI entry points for the same Hydrus recovery engine."""
import argparse
import getpass
import json
import os
from pathlib import Path
import queue
import sys
import threading
import processor

def gui(smoke=False):
    import tkinter as tk
    from tkinter import ttk, filedialog, messagebox
    root = tk.Tk()
    root.title("Hydrus Database Processor · Preview 0.1")
    root.geometry("920x700")
    root.minsize(760, 550)
    frame = ttk.Frame(root, padding=18)
    frame.pack(fill="both", expand=True)
    ttk.Label(frame, text="Hydrus Database Processor", font=("TkDefaultFont", 20, "bold")).pack(anchor="w")
    ttk.Label(frame, text="Experimental • Local only • Never modifies the source database", wraplength=860).pack(anchor="w", pady=(0,12))
    tabs = ttk.Notebook(frame)
    tabs.pack(fill="x")
    offline = ttk.Frame(tabs, padding=12)
    online = ttk.Frame(tabs, padding=12)
    tabs.add(offline, text="Offline database recovery")
    tabs.add(online, text="Live Client API")
    source, dest, port, key = tk.StringVar(), tk.StringVar(), tk.StringVar(value="45869"), tk.StringVar()
    confirmed, full, export_metadata = tk.BooleanVar(), tk.BooleanVar(), tk.BooleanVar(value=True)
    controls = []
    def browse_field(parent, label, var, output=False):
        row = ttk.Frame(parent)
        row.pack(fill="x", pady=3)
        ttk.Label(row, text=label, width=26).pack(side="left")
        entry = ttk.Entry(row, textvariable=var)
        entry.pack(side="left", fill="x", expand=True, padx=5)
        def pick():
            path = filedialog.askdirectory(parent=root, title="Choose new output's parent" if output else "Choose extracted database directory")
            if path:
                var.set(str(Path(path) / "hydrus-recovery" if output else Path(path)))
        btn = ttk.Button(row, text="Browse…", command=pick)
        btn.pack(side="left")
        controls.extend([entry,btn])
    browse_field(offline, "Source database directory", source)
    browse_field(offline, "NEW recovery directory", dest, True)
    check = ttk.Checkbutton(offline, text="Hydrus is completely shut down; this is an offline database or backup.", variable=confirmed)
    check.pack(anchor="w", pady=6)
    deep = ttk.Checkbutton(offline, text="Full integrity check for inspection (slower)", variable=full)
    deep.pack(anchor="w")
    exp = ttk.Checkbutton(offline, text="Also export readable hashes, local tags and saved sessions (additional disk space)", variable=export_metadata)
    exp.pack(anchor="w")
    controls.extend([check,deep,exp])
    ttk.Label(offline, text="Recovery copies the three core database files and sidecars first. Rebuildable\ncaches stay untouched at the source. Candidate data is not ready to replace the live library.", wraplength=850).pack(anchor="w", pady=6)
    row = ttk.Frame(offline); row.pack(fill="x")
    inspect_btn = ttk.Button(row, text="Inspect read-only")
    recover_btn = ttk.Button(row, text="Recover to new directory")
    inspect_btn.pack(side="left", padx=(0,8)); recover_btn.pack(side="left")
    controls.extend([inspect_btn,recover_btn])
    ttk.Label(online, text="Use this first if Hydrus can run. Connects only to 127.0.0.1; performs read-only metadata queries.\nThe access key is never saved or included in reports.", wraplength=850).pack(anchor="w")
    for label,var,mask in [("Local port",port,""),("Access key",key,"*")]:
        row = ttk.Frame(online); row.pack(fill="x",pady=6)
        ttk.Label(row,text=label,width=20).pack(side="left")
        entry = ttk.Entry(row,textvariable=var,show=mask)
        entry.pack(side="left",fill="x",expand=True)
        controls.append(entry)
    api_btn = ttk.Button(online, text="Inspect running Hydrus")
    api_btn.pack(anchor="w")
    controls.append(api_btn)
    progress = ttk.Label(frame, text="Ready")
    progress.pack(fill="x", pady=(12,2))
    bar = ttk.Progressbar(frame, mode="indeterminate")
    bar.pack(fill="x")
    output = tk.Text(frame, wrap="word", height=18, font=("TkFixedFont",10), state="disabled")
    scroll = ttk.Scrollbar(output, command=output.yview)
    output.configure(yscrollcommand=scroll.set)
    scroll.pack(side="right",fill="y")
    output.pack(fill="both",expand=True,pady=8)
    row = ttk.Frame(frame); row.pack(fill="x")
    report = None
    events = queue.Queue()
    stop = threading.Event()
    busy = False
    def show(value):
        output.configure(state="normal"); output.delete("1.0","end"); output.insert("end", value); output.configure(state="disabled")
    def start(fn):
        nonlocal report,busy
        if busy:
            return
        report = None; busy = True; stop.clear()
        for widget in controls: widget.configure(state="disabled")
        cancel_btn.configure(state="normal"); save_btn.configure(state="disabled")
        bar.start(12); show("")
        def work():
            try:
                res = fn(lambda msg: events.put(("progress",msg)), stop.is_set)
                events.put(("result",res))
            except Exception as exc:
                events.put(("error",str(exc)))
        threading.Thread(target=work, daemon=False).start()
    def inspect_clicked():
        if not source.get() or not confirmed.get():
            messagebox.showwarning("Offline source required", "Choose an offline database and confirm Hydrus is stopped.",parent=root);return
        src, deep = source.get(),full.get()
        start(lambda p,s: processor.inspect(src, full=deep, offline_confirmed=True, progress=p, stop=s))
    def recover_clicked():
        if not source.get() or not dest.get() or not confirmed.get():
            messagebox.showwarning("Recovery preflight", "Choose the source and a new recovery directory, and confirm Hydrus is stopped.",parent=root);return
        if messagebox.askyesno("Create a separate recovery copy?", "This can take hours and requires space for the staged core files and candidate. No media or live files will be modified. Proceed?",parent=root):
            src,dst,export = source.get(),dest.get(),export_metadata.get()
            start(lambda p,s: processor.recover(src,dst,offline_confirmed=True,export_metadata=export,progress=p,stop=s))
    def api_clicked():
        local_port, access = port.get(),key.get()
        key.set("")
        start(lambda p,s: processor.api_inventory(int(local_port),access,progress=p,stop=s))
    inspect_btn.configure(command=inspect_clicked); recover_btn.configure(command=recover_clicked); api_btn.configure(command=api_clicked)
    def save():
        if report is None: return
        file = filedialog.asksaveasfilename(parent=root,defaultextension=".json",filetypes=[("JSON report","*.json")])
        if file:
            try:
                with open(file,"x",encoding="utf-8") as out: json.dump(report,out,indent=2,ensure_ascii=False)
            except OSError as exc: messagebox.showerror("Report not saved",str(exc),parent=root)
    save_btn = ttk.Button(row,text="Save JSON report…",command=save,state="disabled")
    save_btn.pack(side="left")
    cancel_btn = ttk.Button(row,text="Cancel safely",command=lambda:stop.set(),state="disabled")
    cancel_btn.pack(side="right")
    def poll():
        nonlocal report,busy
        while True:
            try: kind,value = events.get_nowait()
            except queue.Empty: break
            if kind == "progress":
                progress.configure(text=value)
                continue
            busy = False; bar.stop()
            for widget in controls: widget.configure(state="normal")
            cancel_btn.configure(state="disabled")
            if kind == "result":
                report = value; show(json.dumps(value,indent=2,ensure_ascii=False)); progress.configure(text="Finished • Review report"); save_btn.configure(state="normal")
            else:
                show(value); progress.configure(text="Stopped • Review error and any staged output")
        root.after(100,poll)
    def close():
        if busy:
            if messagebox.askyesno("Stop operation?", "Request cancellation and wait for the current safe step to stop?",parent=root): stop.set()
        else: root.destroy()
    root.protocol("WM_DELETE_WINDOW",close)
    poll()
    if smoke: root.after(250, root.destroy)
    root.mainloop()

def cli(argv):
    p=argparse.ArgumentParser(description="Hydrus Database Processor (experimental). Prints JSON; progress on stderr.")
    sub=p.add_subparsers(dest="command",required=True)
    for name in ("inspect","recover"):
        c=sub.add_parser(name)
        c.add_argument("source")
        c.add_argument("--offline-confirmed",action="store_true",required=True)
        if name=="recover":
            c.add_argument("output")
            c.add_argument("--no-export",action="store_true")
        else: c.add_argument("--full",action="store_true")
    api=sub.add_parser("api")
    api.add_argument("--port",type=int,default=45869)
    api.add_argument("--key-stdin",action="store_true",help="Read API key from stdin, never command arguments")
    args=p.parse_args(argv)
    progress=lambda msg: print(msg,file=sys.stderr,flush=True)
    if args.command=="inspect": return processor.inspect(args.source,full=args.full,offline_confirmed=args.offline_confirmed,progress=progress)
    if args.command=="recover": return processor.recover(args.source,args.output,offline_confirmed=args.offline_confirmed,export_metadata=not args.no_export,progress=progress,stop=lambda:False)
    key=sys.stdin.readline().strip() if args.key_stdin else getpass.getpass("Hydrus API key: ")
    return processor.api_inventory(args.port,key,progress=progress)

if __name__ == "__main__":
    if len(sys.argv)==1:
        gui()
    elif sys.argv[1:] == ["--gui-smoke"]:
        gui(smoke=True)
    else:
        try: print(json.dumps(cli(sys.argv[1:]),ensure_ascii=False,indent=2))
        except (Exception,KeyboardInterrupt) as e:
            print(json.dumps({"status":"failed","error":str(e)}))
            sys.exit(1)
