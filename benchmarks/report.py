"""Generate the standalone evidence report and the Codex companion canvas."""
from pathlib import Path
import collections,csv,datetime,hashlib,html,json,statistics

ROOT=Path(__file__).resolve().parents[1]
OUT=ROOT/'benchmarks/results'
NAMES={'builtin':'静态主题','gif':'双屏 GIF · 30 FPS','mp4':'双屏 MP4 · FFmpeg · 30 FPS','hidden':'托盘后台 · GIF · 30 FPS'}
KINDS={'gpui':'GPUI Kit / Rust','tauri':'Tauri / WebView2 对照'}

def build():
    source=json.loads((OUT/'summary.json').read_text(encoding='utf-8'))
    groups=collections.defaultdict(list)
    for run in source['runs']:groups[(run['scenario'],run['kind'])].append(run)
    for scenario in NAMES:
        for kind in KINDS:
            if len(groups[scenario,kind])!=3:raise RuntimeError('Report requires three complete repetitions per group')
    metrics=['startup_ms','startup_private_mib_peak','cpu_one_core_percent','cpu_machine_percent','private_mib_mean','private_mib_peak','working_set_mib_mean','process_count_max']
    aggregated=[]
    for scenario in NAMES:
        for kind in KINDS:
            runs=groups[scenario,kind];row=dict(scenario=scenario,kind=kind)
            for key in metrics:
                values=[r[key] for r in runs if r[key] is not None]
                if values:row[key]=dict(mean=statistics.mean(values),min=min(values),max=max(values))
            aggregated.append(row)
    optimizations=[]
    for index,name in enumerate(['320×240','960×360（含旋转）','双屏合成']):
        before=[json.loads((ROOT/f'audit/render-before-{n}.json').read_text(encoding="utf-8-sig"))['cases'][index] for n in range(1,4)]
        after=[json.loads((ROOT/f'audit/render-after-{n}.json').read_text(encoding="utf-8-sig"))['cases'][index] for n in range(1,4)]
        old=statistics.mean(r['compose']['mean_ms'] for r in before);new=statistics.mean(r['compose']['mean_ms'] for r in after)
        optimizations.append(dict(case=name,before_ms=old,after_ms=new,reduction_percent=(1-new/old)*100,after_p95_ms=statistics.mean(r['compose']['p95_ms'] for r in after),after_full_ms=statistics.mean(r['compose_rotate_preview']['mean_ms'] for r in after)))
    soak=json.loads((OUT/'soak.json').read_text(encoding="utf-8-sig"))
    background_before=statistics.mean(json.loads((ROOT/f'audit/background-before-{n}.json').read_text(encoding="utf-8-sig"))['private_mib_mean'] for n in range(1,4))
    cpu=json.loads((ROOT/'audit/cpu.json').read_text(encoding='utf-8-sig'))
    gpu=json.loads((ROOT/'audit/gpu.json').read_text(encoding='utf-8-sig'))
    os_info=json.loads((ROOT/'audit/os.json').read_text(encoding='utf-8-sig'))
    ffmpeg=json.loads((ROOT/'tools/ffmpeg/provenance.json').read_text(encoding="utf-8-sig"))
    before=json.loads((ROOT/'audit/original-before.json').read_text(encoding="utf-8-sig"));original=Path(before['source_root'])
    changed=[relative for relative,expected in before['files'].items() if hashlib.sha256((original/relative).read_bytes()).hexdigest()!=expected]
    old_config=Path(before['old_config_path']);config_unchanged=hashlib.sha256(old_config.read_bytes()).hexdigest()==before['old_config_sha256']
    audit=dict(source_files=len(before['files']),changed=changed,old_config_unchanged=config_unchanged,old_config_last_write=datetime.datetime.fromtimestamp(old_config.stat().st_mtime).astimezone().isoformat(),old_config_before_sha256=before['old_config_sha256'],old_config_current_sha256=hashlib.sha256(old_config.read_bytes()).hexdigest(),checked_at=datetime.datetime.now(datetime.timezone.utc).isoformat())
    (ROOT/'audit/original-verification.json').write_text(json.dumps(audit,ensure_ascii=False,indent=2),encoding='utf-8')
    evidence=dict(source=source,aggregated=aggregated,optimizations=optimizations,soak=soak,cpu=cpu,gpu=gpu,os=os_info,ffmpeg=ffmpeg,isolation=audit,background_before_mib=background_before,lifecycle=json.loads((ROOT/'audit/lifecycle.json').read_text(encoding="utf-8-sig")))
    (OUT/'report-data.json').write_text(json.dumps(evidence,ensure_ascii=False,indent=2),encoding='utf-8')
    with (OUT/'summary.csv').open('w',newline='',encoding='utf-8-sig') as file:
        writer=csv.writer(file);writer.writerow(['scenario','version','startup_ms_mean','private_commit_mib_mean','private_commit_mib_peak','cpu_one_core_percent','cpu_machine_percent','working_set_mib_mean','max_processes'])
        for row in aggregated:writer.writerow([NAMES[row['scenario']],KINDS[row['kind']]]+[row.get(k,{}).get('mean','') for k in ['startup_ms','private_mib_mean','private_mib_peak','cpu_one_core_percent','cpu_machine_percent','working_set_mib_mean','process_count_max']])
    def mean(s,k,m):return next(r[m]['mean'] for r in aggregated if r['scenario']==s and r['kind']==k)
    front_reduction=(1-mean('gif','gpui','private_mib_mean')/mean('gif','tauri','private_mib_mean'))*100
    app_mib=source['hardware']['native_exe_bytes']/2**20;old_mib=source['hardware']['baseline_exe_bytes']/2**20;ffmpeg_mib=ffmpeg['exe_bytes']/2**20
    rows=[]
    for row in aggregated:
        def value(key,digits=2):
            v=row.get(key)
            return '—' if not v else f"{v['mean']:.{digits}f} ({v['min']:.{digits}f}–{v['max']:.{digits}f})"
        rows.append('<tr>'+''.join('<td>'+html.escape(str(cell))+'</td>' for cell in [NAMES[row['scenario']],KINDS[row['kind']],value('startup_ms',0),value('private_mib_mean'),value('startup_private_mib_peak'),value('cpu_machine_percent',3),value('working_set_mib_mean'),value('process_count_max',0)])+'</tr>')
    opt_rows=''.join(f"<tr><td>{o['case']}</td><td>{o['before_ms']:.3f}</td><td>{o['after_ms']:.3f}</td><td>{o['reduction_percent']:.1f}%</td><td>{o['after_p95_ms']:.3f}</td><td>{o['after_full_ms']:.3f}</td></tr>" for o in optimizations)
    content=f'''<!doctype html><html lang="zh-CN"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>VK-Cool GPUI 性能实测报告</title>
<style>body{{font:15px/1.7 system-ui,sans-serif;color:#18212b;background:#f6f7f8;margin:0}}main{{max-width:1200px;margin:auto;padding:36px}}h1{{font-size:28px}}h2{{margin-top:34px;font-size:21px}}.lead{{font-size:18px}}.note{{color:#52606e}}table{{border-collapse:collapse;width:100%;font-size:13px;background:white}}td,th{{text-align:left;padding:10px;border-bottom:1px solid #dce1e5}}th{{background:#eef1f4}}.scroll{{overflow:auto}}code{{background:#e8edf1;padding:2px 5px}}li{{margin:6px 0}}a{{color:#006ca8}}.numbers{{display:flex;gap:32px;flex-wrap:wrap;border-block:1px solid #c9d1d8;padding:20px 0}}.numbers strong{{display:block;font-size:24px}}@media print{{body{{background:white}}main{{padding:0}}table{{font-size:10px}}}}</style>
<main><h1>VK-Cool GPUI 性能实测报告</h1><p class="note">{html.escape(source['hardware']['sampled_at'])} · 本机 Windows 发布构建 · 三次独立进程重复测量</p>
<p class="lead">独立 Rust / GPUI Kit 应用已完成。GIF 前台场景的进程树私有提交内存比对照低 {front_reduction:.1f}%。Rust 双屏合成耗时减少 {optimizations[2]['reduction_percent']:.1f}%。</p>
<div class="numbers"><div><strong>{app_mib:.2f} MiB</strong>Rust 应用 exe</div><div><strong>{old_mib:.2f} MiB</strong>Tauri 对照 exe</div><div><strong>{ffmpeg_mib:.2f} MiB</strong>独立 FFmpeg 工具</div></div>
<p>GPUI 应用本体比 Tauri 对照大 {(app_mib/old_mib-1)*100:.1f}%；Tauri 依赖的系统 WebView2 安装体积未计入 exe。FFmpeg 对两种应用均为外部工具，当前完整便携目录包含它；仅用内置主题、图片、GIF 或 Windows 原生解码时可移除该文件。</p>
<h2>环境与方法</h2><p>{html.escape(cpu['Name'].strip())} · {cpu['NumberOfCores']} 核 / {cpu['NumberOfLogicalProcessors']} 线程 · RAM {source['hardware']['ram_bytes']/2**30:.1f} GiB · {html.escape(os_info['Caption'])} {html.escape(os_info['Version'])}。显示适配器：{html.escape('；'.join(g['Name']+' / '+g['DriverVersion'] for g in gpu))}。</p>
<ul><li>GPUI Kit 0.12.0；两边均 release、opt-level=3、thin LTO、codegen-units=1。锁文件保留在项目内。</li><li>每组 3 次，预热 3 秒，采样 12 秒，工作阶段每 100 ms 采集进程树。首帧之前约每 50 ms 采集私有内存；表格峰值是采样近似值。</li><li>窗口均 1180×830。相同固定监控数据；同一份 320×240 测试 GIF / H.264 MP4，输出逻辑尺寸为 960×360 与 320×240，像素旋转回原生 USB 尺寸。测试未发送 USB 命令。</li><li>对照是旧项目源码的独立副本：禁用硬件访问，使用独立配置、WebView2 数据目录和单实例名称，增加计时出口；前端和合成路径保留。记录包含 WebView2 子进程。</li><li>启动时间从创建进程到第一张合成预览完成并经过绘制回调；每轮使用独立重置的配置，Tauri 的隔离 WebView2 数据目录跨轮复用，不清空 OS 文件缓存；这属于上述缓存条件下的重复启动，不是首次安装冷启动。后台模式不报告首帧时间。</li><li>GIF / MP4 的稳态测试播放预解码帧缓存，FFmpeg 在加载后退出；稳态进程数不包括已经退出的解码子进程。桌面其他活动、频率和系统缓存未隔离。完整应用比较的是新版整体实现与隔离旧版；Rust 优化前后比较另外使用同一程序的优化前快照。不能把全部应用差异归因于 GUI 框架。</li></ul>
<h2>完整应用测量</h2><p class="note">数值为三轮均值（最小值–最大值）。CPU 为整机占比，32 逻辑线程下单核 100% 对应整机 3.125%。私有提交不是实际驻留 RAM；工作集为进程树求和，共享页可能重复计数。</p>
<div class="scroll"><table><thead><tr><th>场景</th><th>程序</th><th>首帧 ms</th><th>稳态私有提交 MiB</th><th>首帧前采样峰值 MiB</th><th>整机 CPU %</th><th>工作集 MiB</th><th>最大进程数</th></tr></thead><tbody>{''.join(rows)}</tbody></table></div>
<h2>Rust 代码优化前后</h2><p>每轮 50 帧预热、500 次计时，重复三轮；固定 HUD 数据。合成包含原生 RGB565 输出及需要的旋转，完整路径另加预览缩放转换。该项不含窗口、USB 传输和视频解码。</p>
<div class="scroll"><table><tr><th>画布</th><th>优化前均值 ms</th><th>优化后均值 ms</th><th>耗时减少</th><th>优化后 P95 ms</th><th>合成+旋转+预览均值 ms</th></tr>{opt_rows}</table></div>
<ul><li>矩形屏 HUD 绘图指令按监控值、主题和开关缓存，避免逐帧重复计算圆环、字体轮廓和卡片几何；跨背景回放与全量重绘做逐像素一致性测试。</li><li>逐帧配置投影和媒体匹配通过借用及复用字段完成，避免克隆路径、映射与整份配置。</li><li>预览上限约 15 FPS，后台停止生成预览；仅更新需要动画的屏幕。亮度和旋转缓冲复用。</li><li>关闭设置后退出并销毁 GPUI 应用上下文，转入仅含 Win32 托盘的消息循环，同一个推屏引擎继续工作。后台测试为直接后台启动，未创建图形窗口。旧 RenderImage 显式从 GPUI sprite atlas 移除；FFmpeg 使用逐帧有界读取、独立排空 stderr，每屏解码帧缓存上限 96 MiB。</li></ul>
<p>后台启动策略优化前的私有提交均值为 {background_before:.2f} MiB，最终后台均值为 {mean('hidden','gpui','private_mib_mean'):.2f} MiB。此项比较均为直接后台启动；访问过界面后的系统缓存可能不同。</p>
<h2>持续播放内存检查</h2><p>GIF 预热 10 秒，连续采样 60 秒。前 10 秒私有提交均值 {soak['first_10s_private_mib']:.2f} MiB，后 10 秒 {soak['last_10s_private_mib']:.2f} MiB，差值 {soak['delta_mib']:+.2f} MiB。该短时检查不代表长时间或所有媒体下不存在泄漏，未单独采集 GPU 显存。</p>
<h2>视频兼容与用户选择</h2><p>默认使用 FFmpeg，保留原来的兼容路径；界面可切换 Windows 原生 Media Foundation，也可指定自己的 ffmpeg.exe。已验证 24 FPS H.264 MP4、30 FPS 重采样、非方形输出、缺失文件错误。{html.escape(ffmpeg['version'])}；当前便携工具来自 <a href="https://www.gyan.dev/ffmpeg/builds/">Gyan Windows builds</a>（由 <a href="https://ffmpeg.org/download.html">FFmpeg 下载页</a>链接），下载 SHA-256 校验通过，来源及许可证随文件保留。</p>
<h2>隔离与验证范围</h2><p>测试结果见 <code>audit/tests.log</code>：23 项通过、2 项硬件诊断跳过；界面释放后重建已连续验证三轮，推屏引擎保持运行。原项目 {audit['source_files']} 个记录文件变化数：{len(changed)}；旧配置哈希一致：{config_unchanged}；旧配置最后写入时间 {audit['old_config_last_write']}。旧配置在旧程序运行期间发生变化，用户随后已关闭旧程序；未覆盖或回滚其现有内容。新版本和对照副本的配置写入路径均与旧配置隔离。新程序使用 <code>%LOCALAPPDATA%\\VK-Cool-GPUI</code>，默认只预览；未安装驱动或修改启动项。实体 USB 输出及之前水冷头黑屏不在本轮验收结论内。</p>
<p class="note">原始记录：summary.json、每轮 gpui/tauri JSON（含逐样本进程列表）、summary.csv、report-data.json、render.json、soak.json；复现入口 benchmarks/run.py、benchmarks/soak.py。GPUI 技术依据：<a href="https://gpui-kit.com/docs/getting-started/">官方文档</a>。本报告仅反映这台电脑、这些素材与配置。</p></main></html>'''
    (OUT/'report.html').write_text(content,encoding='utf-8')
    create_canvas(evidence)
    return evidence

def create_canvas(evidence):
    canvas=Path('C:/Users/Administrator/.cursor/projects/d-skPj-VKCooler-vk-cool-lite/canvases/vk-cool-gpui-benchmarks.canvas.tsx')
    prefix='import {useState,useHostTheme,Stack,Row,Grid,H1,H2,Text,Button,BarChart,Table,Divider,Callout} from "cursor/canvas";\nconst evidence='+json.dumps(evidence,ensure_ascii=False)+';\n'
    view=r'''
const scenarios=["builtin","gif","mp4","hidden"];
const names:Record<string,string>={builtin:"静态主题",gif:"双屏 GIF",mp4:"双屏 MP4 / FFmpeg",hidden:"托盘后台 / GIF"};
const definitions={
  private_mib_mean:{title:"进程树稳态私有提交内存",unit:" MiB",digits:2},
  cpu_machine_percent:{title:"整机 CPU 占用",unit:"%",digits:3},
  startup_ms:{title:"启动到首张预览绘制",unit:" ms",digits:0},
  working_set_mib_mean:{title:"进程树工作集总和",unit:" MiB",digits:2},
};
export default function PerformanceReport(){
 const theme=useHostTheme();
 const [metric,setMetric]=useState<keyof typeof definitions>("private_mib_mean");
 const spec=definitions[metric];
 const selected=metric==="startup_ms"?scenarios.filter(s=>s!=="hidden"):scenarios;
 const rows=evidence.aggregated as Array<Record<string,any>>;
 const find=(s:string,k:string,m:string)=>rows.find(r=>r.scenario===s&&r.kind===k)?.[m]?.mean;
 const ratio=(1-find("gif","gpui","private_mib_mean")/find("gif","tauri","private_mib_mean"))*100;
 const hardware=evidence.source.hardware;
 const mib=(v:number)=>(v/1048576).toFixed(2);
 return <Stack gap={20} style={{padding:24,maxWidth:1120,margin:"0 auto",background:theme.bg.editor,color:theme.text.primary}}>
  <H1>VK-Cool GPUI 性能实测</H1>
  <Text>{hardware.sampled_at} · Ryzen 9 7950X / 32 线程 · {Math.round(hardware.ram_bytes/1073741824)} GiB RAM · Windows release</Text>
  <Callout title="结果与取舍" tone="info">GIF 前台私有提交内存比隔离旧版低 {ratio.toFixed(1)}%；Rust 双屏合成耗时减少 {evidence.optimizations[2].reduction_percent.toFixed(1)}%。GPUI 程序 exe 比对照更大；后台结果见下方实测。</Callout>
  <Row gap={32} wrap>
   <Stack gap={2}><H2>{mib(hardware.native_exe_bytes)} MiB</H2><Text>GPUI 应用 exe</Text></Stack>
   <Stack gap={2}><H2>{mib(hardware.baseline_exe_bytes)} MiB</H2><Text>Tauri 对照 exe</Text></Stack>
   <Stack gap={2}><H2>{mib(evidence.ffmpeg.exe_bytes)} MiB</H2><Text>独立 FFmpeg 工具，两版本均外置</Text></Stack>
  </Row>
  <Divider/>
  <Row gap={8} wrap>{(Object.keys(definitions) as Array<keyof typeof definitions>).map(key=><Button key={key} variant={metric===key?"primary":"secondary"} onClick={()=>setMetric(key)}>{definitions[key].title}</Button>)}</Row>
  <H2>{spec.title} · 三轮均值</H2>
  <Text>纵轴：{spec.unit.trim()}；CPU 为整机占比。图例：GPUI Kit / Rust 与 Tauri / WebView2。</Text>
  <BarChart categories={selected.map(s=>names[s])} series={[
    {name:"GPUI Kit / Rust",data:selected.map(s=>find(s,"gpui",metric))},
    {name:"Tauri / WebView2",data:selected.map(s=>find(s,"tauri",metric))},
  ]} height={280} valueSuffix={spec.unit} showValues/>
  <Text>横轴：测试场景。来源：本机 benchmarks/results/summary.json · 每组 3 次，预热 3 秒、采样 12 秒；USB 禁用，含 WebView2 子进程。</Text>
  <Table headers={["场景","程序",spec.title+" / "+spec.unit.trim(),"三轮最小–最大"]} columnAlign={["left","left","right","right"]} rows={rows.filter(r=>selected.includes(r.scenario)).map(r=>[
   names[r.scenario],r.kind==="gpui"?"GPUI / Rust":"Tauri / WebView2",r[metric].mean.toFixed(spec.digits),r[metric].min.toFixed(spec.digits)+"–"+r[metric].max.toFixed(spec.digits)
  ])}/>
  <Text>私有提交不是驻留 RAM；工作集按进程求和，共享页可能重复计算。系统 WebView2 安装体积未计入对照 exe。完整程序差异包含实现优化，不能全部归因于 GUI 框架。</Text>
  <H2>Rust 合成代码优化前后</H2>
  <Table headers={["画布","优化前 ms","优化后 ms","耗时减少","优化后 P95 ms"]} rows={evidence.optimizations.map(o=>[o.case,o.before_ms.toFixed(3),o.after_ms.toFixed(3),o.reduction_percent.toFixed(1)+"%",o.after_p95_ms.toFixed(3)])}/>
  <Text>来源：audit/render-before-1..3.json 与 render-after-1..3.json。每轮预热 50 帧、计时 500 帧，固定监控值；包含合成和所需旋转，不含 USB、窗口及解码。</Text>
  <Grid columns={2} gap={24}>
   <Stack gap={8}><H2>持续播放内存</H2><Text>GIF 预热 10 秒后采样 60 秒。前 10 秒 {evidence.soak.first_10s_private_mib.toFixed(2)} MiB，后 10 秒 {evidence.soak.last_10s_private_mib.toFixed(2)} MiB，差值 {evidence.soak.delta_mib.toFixed(2)} MiB。</Text><Text>短时检查不代表所有素材下的长期表现；未单独采集 GPU 显存。</Text></Stack>
   <Stack gap={8}><H2>兼容与隔离</H2><Text>默认 FFmpeg，可切换 Windows 原生解码及指定 ffmpeg.exe。23 项测试通过，2 项硬件诊断跳过。</Text><Text>原项目 {evidence.isolation.source_files} 个记录文件变化 {evidence.isolation.changed.length} 个；旧配置哈希一致：{String(evidence.isolation.old_config_unchanged)}。旧配置存在运行期间的变化，用户已关闭旧程序，当前内容已保留；新旧写入路径独立。未安装驱动或修改启动项。</Text></Stack>
  </Grid>
  <Text>本轮仅验证预览与软件路径。实体 USB 输出和之前水冷头黑屏不在验收结论内。原始逐样本记录、CPU 单核口径、启动内存峰值与环境详情见同目录 HTML 报告及 report-data.json。</Text>
 </Stack>;
}
'''
    canvas.write_text(prefix+view,encoding='utf-8')

if __name__=='__main__':build()
