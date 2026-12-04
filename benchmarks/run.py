"""Windows process-tree measurements. Run only against isolated preview executables.
Usage: python benchmarks/run.py --repeats 3 --seconds 12 --warmup 3
Requires psutil. No USB, registry, driver, startup or original configuration changes.
"""
import argparse, json, os, pathlib, platform, statistics, subprocess, time
import psutil

ROOT = pathlib.Path(__file__).resolve().parents[1]
OUTPUT = ROOT / "benchmarks" / "results"
NATIVE = ROOT / "target/release/vk-cool-gpui.exe"
BASELINE = ROOT / "benchmarks/tauri-baseline/src-tauri/target/release/vk-cool-lite.exe"

def sample_tree(pid):
    try:
        parent = psutil.Process(pid)
        procs = [parent] + parent.children(recursive=True)
    except psutil.Error:
        return None
    rows = []
    for process in procs:
        try:
            mem, cpu = process.memory_info(), process.cpu_times()
            rows.append(dict(pid=process.pid, name=process.name(), private_bytes=mem.private,
                             working_set_bytes=mem.rss, cpu_seconds=cpu.user+cpu.system))
        except psutil.Error:
            pass
    return rows

def terminate_process_tree(proc, timeout=5):
    children = []
    parent = None
    try:
        parent = psutil.Process(proc.pid)
        children = parent.children(recursive=True)
    except psutil.Error:
        pass
    targets = children + ([parent] if parent is not None else [])
    for process in targets:
        try:
            if process.is_running():
                process.terminate()
        except psutil.Error:
            pass
    if targets:
        _, alive = psutil.wait_procs(targets, timeout=timeout)
        for process in alive:
            try:
                process.kill()
            except psutil.Error:
                pass
        if alive:
            psutil.wait_procs(alive, timeout=2)
    if proc.poll() is None:
        try:
            proc.terminate()
            proc.wait(timeout=timeout)
        except (OSError, subprocess.TimeoutExpired):
            try:
                proc.kill()
                proc.wait(timeout=2)
            except (OSError, subprocess.TimeoutExpired):
                pass
    else:
        try:
            proc.wait(timeout=1)
        except (OSError, subprocess.TimeoutExpired):
            pass

def measure(kind, scenario, repeat, seconds, warmup):
    exe = NATIVE if kind == "gpui" else BASELINE
    profile = OUTPUT / "profiles" / f"{kind}-{scenario}-{repeat}"
    profile.mkdir(parents=True, exist_ok=True)
    cfg = dict(fps=30, brightness=88, pushing=True, swap_rb=True,
               show_cpu_temp=True, show_cpu_usage=True, show_gpu_temp=True, show_clock=True)
    if scenario != "builtin":
        extension="mp4" if scenario=="mp4" else "gif"
        cfg.update(media_kind="video" if extension=="mp4" else "gif", media_path=str(ROOT / f"benchmarks/fixtures/motion.{extension}"))
    (profile / "config.json").write_text(json.dumps(cfg), encoding="utf-8")
    ready = profile / "ready.txt"
    if ready.exists(): ready.unlink()
    args = [str(exe), "--fixed-telemetry", "--duration-ms", str(int((warmup+seconds+5)*1000)), "--ready-file", str(ready)]
    if scenario == "hidden": args.append("--hidden" if kind == "gpui" else "--silent")
    env = dict(os.environ, VK_GPUI_CONFIG_DIR=str(profile))
    if kind=="gpui":env["VK_GPUI_BENCH_NAMESPACE"]="benchmark"
    env["PATH"]=str(ROOT / "tools/ffmpeg")+os.pathsep+env.get("PATH","")
    with (profile / "application.log").open("w", encoding="utf-8") as logfile:
        start = time.perf_counter()
        proc = subprocess.Popen(args, env=env, cwd=ROOT, stdout=logfile, stderr=logfile)
        try:
            startup_ms = None
            startup_samples=[]
            last_startup_sample=-1
            while time.perf_counter()-start < 20:
                if time.perf_counter()-last_startup_sample>=.05:
                    processes=sample_tree(proc.pid) or []
                    startup_samples.append(dict(t=time.perf_counter()-start,processes=processes,private_bytes=sum(p['private_bytes'] for p in processes)))
                    last_startup_sample=time.perf_counter()
                if ready.exists(): startup_ms=(time.perf_counter()-start)*1000; break
                if proc.poll() is not None: raise RuntimeError(f"{kind} exited before ready: {proc.returncode}")
                if scenario == "hidden" and time.perf_counter()-start >= 1: break
                time.sleep(.01)
            if scenario != "hidden" and startup_ms is None: raise RuntimeError(f"{kind} did not paint preview")
            time.sleep(warmup)
            rows=[]
            measured_start=time.perf_counter()
            while time.perf_counter()-measured_start <= seconds:
                processes=sample_tree(proc.pid)
                if not processes: raise RuntimeError(f"{kind} ended during measurement")
                rows.append(dict(t=time.perf_counter()-measured_start,processes=processes,
                                 private_bytes=sum(p["private_bytes"] for p in processes),
                                 working_set_bytes=sum(p["working_set_bytes"] for p in processes),
                                 process_count=len(processes)))
                time.sleep(.1)
            # CPU is summed per PID so exited children do not make cumulative CPU fall backwards.
            first,last={},{}
            for row in rows:
                for p in row["processes"]:
                    first.setdefault(p["pid"],p["cpu_seconds"])
                    last[p["pid"]]=p["cpu_seconds"]
            elapsed=rows[-1]["t"]-rows[0]["t"]
            cpu=sum(last[pid]-first[pid] for pid in last)/elapsed*100
            result=dict(kind=kind,scenario=scenario,repeat=repeat,startup_ms=startup_ms,
                        startup_private_mib_peak=max(r['private_bytes'] for r in startup_samples)/2**20,
                        cpu_one_core_percent=cpu,cpu_machine_percent=cpu/psutil.cpu_count(),
                        private_mib_mean=statistics.mean(r["private_bytes"] for r in rows)/2**20,
                        private_mib_peak=max(r["private_bytes"] for r in rows)/2**20,
                        working_set_mib_mean=statistics.mean(r["working_set_bytes"] for r in rows)/2**20,
                        process_count_max=max(r["process_count"] for r in rows),duration_s=elapsed,raw=rows,startup_raw=startup_samples)
            # Test processes self-terminate. Do not kill arbitrary matching process names.
            try:
                proc.wait(timeout=20)
            except subprocess.TimeoutExpired:
                terminate_process_tree(proc)
        finally:
            terminate_process_tree(proc)
    saved=json.loads((profile/"config.json").read_text(encoding="utf-8"))
    expected={k:v for k,v in cfg.items()}
    if any(saved.get(k)!=v for k,v in expected.items()):
        raise RuntimeError(f"benchmark configuration changed during {kind}-{scenario}-{repeat}; rerun this sample")
    (OUTPUT / f"{kind}-{scenario}-{repeat}.json").write_text(json.dumps(result,indent=2),encoding="utf-8")
    return {k:v for k,v in result.items() if k not in ('raw','startup_raw')}

def main():
    parser=argparse.ArgumentParser();parser.add_argument("--preserve-other-kinds",action="store_true");parser.add_argument("--repeats",type=int,default=3);parser.add_argument("--seconds",type=float,default=12);parser.add_argument("--warmup",type=float,default=3);parser.add_argument("--kinds",default="gpui,tauri");parser.add_argument("--scenarios",default="builtin,gif,mp4,hidden");args=parser.parse_args()
    OUTPUT.mkdir(parents=True,exist_ok=True)
    hardware=dict(platform=platform.platform(),cpu_logical=psutil.cpu_count(),ram_bytes=psutil.virtual_memory().total,
                  native_exe_bytes=NATIVE.stat().st_size,baseline_exe_bytes=BASELINE.stat().st_size,
                  sampled_at=time.strftime("%Y-%m-%dT%H:%M:%S%z"),warmup_s=args.warmup,sample_s=args.seconds,repeats=args.repeats)
    results=[]
    if args.preserve_other_kinds and (OUTPUT/"summary.json").exists():
        previous=json.loads((OUTPUT/"summary.json").read_text(encoding="utf-8"))
        results=[r for r in previous["runs"] if r["kind"] not in args.kinds.split(",")]
    for scenario in args.scenarios.split(","):
        # Alternate launch order to reduce systematic warm-cache/temperature bias.
        for repeat in range(1,args.repeats+1):
            kinds=args.kinds.split(",");kinds=kinds if repeat%2 else kinds[::-1]
            for kind in kinds:
                result=measure(kind,scenario,repeat,args.seconds,args.warmup);results.append(result)
                print(json.dumps(result),flush=True)
                (OUTPUT/"summary.json").write_text(json.dumps(dict(hardware=hardware,runs=results),indent=2),encoding="utf-8")
    subprocess.run([str(NATIVE),"--bench-render",str(OUTPUT/"render.json")],check=True,cwd=ROOT)

if __name__ == "__main__": main()
