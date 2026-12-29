//! pii-graph: 海量人员信息 → 实体去重图 → 3 层可视化探查

mod api;
mod audit;
mod auth;
mod callin;
mod clean;
mod demo;
mod dmp;
mod graph;
mod guard;
mod import;
mod ingest;
mod model;
mod normalize;
mod parse;
mod parts;
mod region;
mod repack;
mod scan;
mod seg;
mod stage;
use seg as seg_db;
mod store;
mod tools;

use std::path::PathBuf;

mod sys;

use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "pii-graph", version, about = "海量人员数据去重建图 + Web 关系图谱探查")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// 导入文本 / 表格 / SQL / vCard / MySQL .ibd 数据（--only-dmp 时只处理 Oracle .dmp）
    Ingest {
        #[arg(long, default_value = "db")]
        db: PathBuf,
        /// 文件或目录，可重复
        #[arg(long = "input", short = 'i', num_args = 1..)]
        input: Vec<PathBuf>,
        /// auto | labeled | delimited | sql | regex | ibd | dmp（详见 src/import 注册表）
        #[arg(long, default_value = "auto")]
        format: String,
        /// 只处理输入中的 Oracle .dmp 文件（默认混合输入里的 .dmp 也会自动抽取，并与其他格式一起导入）
        #[arg(long)]
        only_dmp: bool,
        /// 配合 --format regex 使用，需带命名捕获组
        #[arg(long)]
        pattern: Option<String>,
        /// 0 = 自动（每盘 per_disk × 磁盘数，受 CPU 约束）
        #[arg(long, default_value_t = 0)]
        workers: usize,
        /// 每块物理磁盘的并发读线程数（SSD 4~8，机械盘 2）
        #[arg(long, default_value_t = 2)]
        per_disk: usize,
        /// 断点落盘间隔（秒）
        #[arg(long, default_value_t = 5)]
        ckpt_secs: u64,
        /// 每批落盘阈值（行数）。0 = 按页缓存自动算（推荐）
        #[arg(long, default_value_t = 0)]
        batch: usize,
        /// 只导前 N 条，调试用
        #[arg(long)]
        limit: Option<u64>,
        /// 断点续传：跳过已完成的文件
        #[arg(long, default_value_t = true)]
        resume: bool,
        /// 每批提交都 fsync（最安全；默认只在断点/收尾时 fsync，快得多）
        #[arg(long)]
        durable_immediate: bool,
        /// 清空数据库后重新导入
        #[arg(long)]
        reset: bool,
    },
    /// 列出导入格式注册表（每种格式支持的具体实现、扩展名、优先级）
    Impls {
        /// 只看某个格式：labeled | delimited | sql | regex | vcf | sheet | dmp | ibd
        #[arg(long)]
        family: Option<String>,
    },
    /// 诊断：不写库，看文件能不能读、列怎么切、每行产出几个实体
    Scan {
        /// 文件或目录，可重复
        #[arg(long = "input", short = 'i', num_args = 1..)]
        input: Vec<PathBuf>,
        /// 每个文件抽样多少行
        #[arg(long, default_value_t = 20000)]
        limit: u64,
        /// 打印前几行原文
        #[arg(long, default_value_t = 5)]
        show: usize,
    },
    /// 核对：把一个值（姓名/身份证/电话/地址）所在的每条记录原样打出来，看有没有串人
    Audit {
        #[arg(long, default_value = "db")]
        db: PathBuf,
        /// 要核对的值，例如自己的身份证号
        #[arg(long, short)]
        q: String,
        /// 每个实体最多看多少条记录
        #[arg(long, default_value_t = 10)]
        records: usize,
        /// 每条记录最多打几个实体
        #[arg(long, default_value_t = 12)]
        ents: usize,
    },
    /// 库自检：验证 post/记录表编码与"实体的命中记录里真的有它"（防串人）
    Verify {
        #[arg(long, default_value = "db")]
        db: PathBuf,
        /// 每类实体抽样多少个做交叉核对
        #[arg(long, default_value_t = 200)]
        sample: usize,
    },
    /// 排查：某条数据为什么没进库（定位原文 + 各解析器结果 + 库里是否存在）
    Why {
        #[arg(long = "input", short = 'i', num_args = 1..)]
        input: Vec<PathBuf>,
        /// 要查的字串，例如 王小明
        #[arg(long)]
        text: String,
        /// 最多显示几处命中
        #[arg(long, default_value_t = 5)]
        max: usize,
        /// 顺便检查该字串在库里是否存在
        #[arg(long)]
        db: Option<PathBuf>,
    },
    /// 运维小工具（目前：批量改文件的修改时间/创建时间）
    Tools {
        /// 目标时间，本地时区：`YYYY-MM-DD[ HH:MM[:SS]]`，例如 "1970-01-10 00:13:33"
        #[arg(long)]
        date: Option<String>,
        /// 要改的文件，可写多个；也支持通配符展开后的列表
        #[arg(long = "input", short = 'i', num_args = 1..)]
        input: Vec<PathBuf>,
        /// 只打印将要改成什么，不实际修改
        #[arg(long)]
        dry_run: bool,
    },
    /// 启动 Web 服务
    Serve {
        #[arg(long, default_value = "db")]
        db: PathBuf,
        #[arg(long, default_value = "./web")]
        web: PathBuf,
        #[arg(long, default_value_t = 8787)]
        port: u16,
        /// 读 v2 段目录（build 产出的目录）而不是 redb 库
        #[arg(long)]
        seg: bool,
        /// 关掉「代切换热加载」（默认开：导入完成后 2 秒内自动用上新数据）
        #[arg(long)]
        no_reload: bool,
        /// 同一 IP 连续输错几次密码就封（默认 3）
        #[arg(long, default_value_t = guard::DEFAULT_MAX_FAIL)]
        max_fail: u32,
        /// 密码爆破封禁天数（默认 7）
        #[arg(long, default_value_t = guard::DEFAULT_FAIL_DAYS)]
        fail_days: u64,
        /// 攻击特征封禁天数，0 = 永久（默认 30）
        #[arg(long, default_value_t = guard::DEFAULT_ATTACK_DAYS)]
        attack_days: u64,
        /// 黑名单文件路径（默认库旁边 `<db>.guard.json`）
        #[arg(long)]
        guard_file: Option<PathBuf>,
        /// 受信代理网段（逗号分隔，只有这些来源的转发头才采信）；
        /// 默认回环 + 私网 + docker 网关，因为 cloudflared 在容器里回源
        #[arg(long)]
        trust_proxies: Option<String>,
        /// 关掉「来电联动」：默认开，只有 127.0.0.1 直连 + 指定帐号才会拿到号码
        #[arg(long)]
        no_callin: bool,
        /// 通话记录库路径（默认 macOS 的 ~/Library/Application Support/CallHistoryDB/CallHistory.storedata）
        #[arg(long)]
        callin_db: Option<PathBuf>,
        /// 允许看来电号码的帐号（默认 xxyxx）
        #[arg(long, default_value = "xxyxx")]
        callin_user: String,
        /// 「当前来电」的时间窗口（秒，默认 60）
        #[arg(long, default_value_t = 60)]
        callin_window: i64,
    },
    /// 构建 v2 段：解析 → 外部排序 → 顺序写出（无随机写，无悬崖）
    Build {
        #[arg(long, default_value = "db")]
        db: PathBuf,
        /// 文件或目录，可重复；也支持 `--input dir1 dir2`
        #[arg(long, num_args = 1..)]
        input: Vec<PathBuf>,
        #[arg(long, default_value = "auto")]
        format: String,
        /// 只处理输入中的 Oracle .dmp 文件（默认混合输入里的 .dmp 也会自动抽取，并与其他格式一起导入）
        #[arg(long)]
        only_dmp: bool,
        #[arg(long)]
        pattern: Option<String>,
        /// 排序块内存预算（条数）
        #[arg(long, default_value_t = 4_000_000)]
        chunk: usize,
        /// 解析线程数（0 = 自动，min(核数, 8)）
        #[arg(long, default_value_t = 8)]
        threads: usize,
        /// 网络卷（/Volumes/...）上的输入先拷到本地盘再解析：auto | on | off
        #[arg(long, default_value = "auto")]
        stage: String,
        /// 暂存目录（默认系统临时目录，处理后自动删除）
        #[arg(long)]
        stage_dir: Option<PathBuf>,
        /// 解析前看文件头 500 KB 预判：认不出姓名/电话/身份证/地址的文件直接跳过（不读、不拷贝）
        #[arg(long, default_value = "on")]
        precheck: String,
        /// 构建成功后删掉所有旧代与遗留文件，只保留本次结果（关系完全重新生成）
        #[arg(long)]
        reset: bool,
        /// 分段结果落盘，中断后接着跑（默认开）
        #[arg(long, default_value_t = true)]
        job_cache: bool,
        /// 断点缓存上限（GB），超了只保留前缀
        #[arg(long, default_value_t = 16.0)]
        job_cache_gb: f64,
        /// 重新遍历输入目录并重做预检（默认断点直接沿用上次的清单，不再扫描/算大小）
        #[arg(long)]
        rescan: bool,
        /// 「解析好、还没合并」的结果最多占多少内存（GB）；0 = 按物理内存自动（RAM/8，夹在 1–8 GB）。
        /// 超过就自动把这段结果落盘、腾出内存，避免把整机内存吃穿后 abort
        #[arg(long, default_value_t = 0.0)]
        mem_gb: f64,
        /// 写 orig.dat（每条记录的来源文件+行号，占库容约 16%）。默认不写，
        /// 只有要 `audit` 追到原文行时才需要
        #[arg(long)]
        orig: bool,
        /// 救援用：上次在「合并写段」阶段崩了、半成品里 run 文件都在，但还没有
        /// 解析检查点（旧版本）。加上它直接从合并继续，不再重跑解析
        #[arg(long)]
        resume_merge: bool,
        /// 严格校验（默认开）：校验位不对的身份证、非 14–22 位脏号、号段未分配的手机号
        /// 解析出来就丢掉，不落库。想全量保留（含脏号）用 --strict off
        #[arg(long, default_value = "on")]
        strict: String,
        /// 并行搬运线程数（网络卷 → 本地盘，默认 4）。SMB 单流约 10 MB/s，多流可跑满链路
        #[arg(long, default_value_t = 4)]
        copy_threads: usize,
        /// 号段收紧（默认 off）：on 时再按"已分配号段表"丢掉 154/164/194 这类预留号段。
        /// 默认只按结构判定（11 位、1 开头、第二位 3–9），因为号段一直在增，
        /// 拿过期的表当过滤器会把新放号的真人误杀
        #[arg(long, default_value = "off")]
        phone_segments: String,
        /// 强制重导：路径里含该子串的文件即使已入库也按当前解析规则再导一遍
        /// （结果落进新段，旧段保留；查询取并集）。用来修旧规则落的库，不必 --reset
        #[arg(long)]
        redo: Vec<String>,
        /// 记录表（refs）落盘编码：deflate = 按 32KB 块 zlib 压缩（默认，规整数据实测压到 2~3%），
        /// raw = v3 明文 refs.dat。只影响新封的段；老段仍按各自 manifest 里的 refs_codec 读
        #[arg(long, default_value = "deflate")]
        refs_codec: String,
        /// 分批封段的批次上限（GB，可带小数；0 = 不分批，整批封一段）。
        /// 给大语料用：每批解析完就独立封成一段、登记进 PARTS，马上可查，
        /// 磁盘峰值只跟一批有关，不用等全量跑完才见到数据
        #[arg(long, default_value_t = 200.0)]
        part_bytes: f64,
    },
    /// 停止正在运行的服务（读 <db>.pid，先 TERM，5 秒不退就 KILL）
    Stop {
        #[arg(long, default_value = "db")]
        db: PathBuf,
    },
    /// 帐号管理：建帐号、改密码、授权可查询的数据类型
    User {
        #[command(subcommand)]
        cmd: UserCmd,
    },
    /// 列出所有段（多段拼装）；--drop 删掉某一段（先出清单再删目录）
    Parts {
        #[arg(long, default_value = "db")]
        db: PathBuf,
        /// 要删掉的段目录名（如 gen-1797...）；只删一个
        #[arg(long)]
        drop: Option<String>,
        /// 配合 --drop：只出清单、真的删目录
        #[arg(long)]
        yes: bool,
    },
    /// 隐私清理：删掉已封段 manifest.json 里的源文件名/路径，改写为 sources.idx（只留路径哈希+大小）
    Scrub {
        #[arg(long, default_value = "db")]
        db: PathBuf,
    },
    /// 清掉已入库的非法值（身份证/手机号/脏姓名）：不重解析源文件、不重建整库，只重写有问题的段
    Clean {
        #[arg(long, default_value = "db")]
        db: PathBuf,
        /// 只处理这些段（目录名，如 gen-1797444555026），可重复；默认所有已封段
        #[arg(long = "part", num_args = 1..)]
        part: Vec<String>,
        /// 清哪几类：idcard,phone,name（默认 idcard,phone）
        #[arg(long, default_value = "idcard,phone")]
        kinds: String,
        /// 只统计会清掉多少、占多少空间，不落盘
        #[arg(long)]
        dry_run: bool,
        /// 保留旧段目录（默认成功后删除，回收磁盘）
        #[arg(long)]
        keep_old: bool,
        /// 空间不够也硬写（可能写满盘）
        #[arg(long)]
        force: bool,
    },
    /// 就地重压段的记录表（refs）：只把 refs.dat 换成块压缩的 refs.blk，不动字典/倒排/段名。
    /// 老段想省空间靠它；重启 serve 后才真正释放旧 refs.dat 占的空间
    Repack {
        #[arg(long, default_value = "db")]
        db: PathBuf,
        /// 只处理这些段（目录名片段，可重复）；默认所有已登记段
        #[arg(long = "part", num_args = 1..)]
        part: Vec<String>,
        /// 目标编码：deflate（压）/ raw（还原成明文）
        #[arg(long, default_value = "deflate")]
        codec: String,
        /// 只算能省多少，不写盘
        #[arg(long)]
        dry_run: bool,
        /// 并行段数（默认 4；每段一条 zlib 流，8 核可以给 8）
        #[arg(long, default_value_t = 4)]
        jobs: usize,
        /// 只修 manifest 的 max_record（早期几个大段把它写成了「记录数-1」，
        /// 尾部记录会被越界判断挡住、查不到），不换编码
        #[arg(long)]
        fix_max_rec: bool,
    },
    /// 核对导入完整性：源目录里的文件和库里记录的文件逐条对齐，看有没有漏
    Files {
        #[arg(long, default_value = "db")]
        db: PathBuf,
        /// 和 build 用同一批输入：目录会递归，也可以直接给文件
        #[arg(long, required = true)]
        input: Vec<PathBuf>,
        /// 最多列出多少条明细（默认 20）
        #[arg(long, default_value_t = 20)]
        show: usize,
    },
    /// 看统计
    Stats {
        #[arg(long, default_value = "db")]
        db: PathBuf,
        #[arg(long)]
        seg: bool,
    },
    /// 数据覆盖：库里到底收过哪些文件、给定目录里还有多少没导入
    Coverage {
        #[arg(long, default_value = "db")]
        db: PathBuf,
        /// 要对照的目录（可重复）：打印其中还没入库的文件数与体积
        #[arg(long = "against", num_args = 1..)]
        against: Vec<PathBuf>,
        /// 未入库清单最多列几个
        #[arg(long, default_value_t = 10)]
        top: usize,
    },
    /// 命令行快速查一个人
    Query {
        #[arg(long, default_value = "db")]
        db: PathBuf,
        #[arg(long)]
        seg: bool,
        #[arg(long, short)]
        q: String,
        #[arg(long, default_value_t = 2)]
        depth: u32,
        #[arg(long, default_value_t = 20)]
        fanout: usize,
    },
    /// 造演示数据
    /// 隐藏：探测某节点
    #[command(hide = true)]
    Probe {
        #[arg(long, default_value = "db")]
        db: PathBuf,
        #[arg(long)]
        id: String,
    },
    /// 隐藏：整理数据库（回收空洞）
    #[command(hide = true)]
    Compact {
        #[arg(long, default_value = "db")]
        db: PathBuf,
    },
    /// 隐藏：统计库内真实数据量（键+值字节）
    #[command(hide = true)]
    SizeScan {
        #[arg(long, default_value = "db")]
        db: PathBuf,
    },
    /// 隐藏：只解析不落库，测「读+切+归一化」的纯吞吐
    #[command(hide = true)]
    ParseRate {
        #[arg(long)]
        input: PathBuf,
        #[arg(long, default_value_t = 1)]
        threads: usize,
        /// 读缓冲大小（MB）
        #[arg(long, default_value_t = 4)]
        buf_mb: usize,
        /// 用固定大小分块读自己切行（不分块时走 BufRead::split，每行一次分配）
        #[arg(long)]
        chunked: bool,
    },
    /// 隐藏：裸 redb 写入基准
    #[command(hide = true)]
    BenchKv {
        #[arg(long, default_value_t = 1000000)]
        keys: u64,
        #[arg(long, default_value_t = 40)]
        vlen: usize,
    },
    /// 直读老式 Oracle exp 导出的 .dmp（不需要 Oracle 实例、不跑 imp）
    Dmp {
        /// dump 文件本体
        #[arg(long = "input", short = 'i')]
        input: PathBuf,
        /// 抽取结果目录（每表一个 TSV，表头是系统认识的中文列名）
        #[arg(long, default_value = "./data/dmp-out")]
        out: PathBuf,
        /// 只导这些表，逗号分隔（空 = 全部）
        #[arg(long)]
        tables: Option<String>,
        /// 每表最多导多少行，调试用（0 = 不限）
        #[arg(long, default_value_t = 0)]
        max_rows: u64,
        /// 只盘点各表行数/命中数，不落地
        #[arg(long, default_value_t = false)]
        scan: bool,
        /// 一行至少几个实体才算数（默认 2）
        #[arg(long, default_value_t = 2)]
        min_ents: usize,
        /// 每表打印前 N 行解码结果，诊断用（0 = 不打印）
        #[arg(long, default_value_t = 0)]
        show: usize,
        /// 断点续跑：中断后再执行同一条命令，从上次导出到的表继续
        #[arg(long, default_value_t = false)]
        resume: bool,
    },
    GenDemo {
        #[arg(long, default_value = "./data/sample")]
        out: PathBuf,
        #[arg(long, default_value_t = 4000)]
        rows: usize,
        /// 按「户」结构生成单个大 txt（重复度接近真实人口/卡口数据），用于压测
        #[arg(long, default_value_t = false)]
        flat: bool,
        #[arg(long, default_value = "PART.A01")]
        name: String,
    },
}

#[derive(Subcommand)]
enum UserCmd {
    /// 新建普通帐号（必须指定允许查询的身份证 / 手机号）
    Add {
        #[arg(long, default_value = "db")]
        db: PathBuf,
        /// 帐号名
        #[arg(long)]
        user: String,
        /// 密码；不填则交互式输入（不回显）
        #[arg(long)]
        password: Option<String>,
        /// 允许查询的号码，逗号分隔，可带 idcard:/phone: 前缀，例如 "13900000001,110101199001011234"
        #[arg(long)]
        allow: String,
    },
    /// 修改密码
    Passwd {
        #[arg(long, default_value = "db")]
        db: PathBuf,
        #[arg(long)]
        user: String,
        /// 密码；不填则交互式输入（不回显）
        #[arg(long)]
        password: Option<String>,
    },
    /// 修改帐号允许查询的号码（整份覆盖）
    Allow {
        #[arg(long, default_value = "db")]
        db: PathBuf,
        #[arg(long)]
        user: String,
        /// 逗号分隔：身份证号 / 手机号，可带 idcard:/phone: 前缀
        #[arg(long)]
        allow: String,
    },
    /// 列出所有帐号
    List {
        #[arg(long, default_value = "db")]
        db: PathBuf,
    },
    /// 删除帐号
    Del {
        #[arg(long, default_value = "db")]
        db: PathBuf,
        #[arg(long)]
        user: String,
    },
}

/// 构建可能连跑几小时。macOS 的 libmalloc 在系统内存 / swap 见底时会把 `vm_map_enter`
/// 失败报成 `malloc: *** error for object …: pointer being freed was not allocated`
/// 然后 SIGABRT —— 那句话是**内存吃穿**，不是双重释放，也不是数据问题，但整轮进度当场作废。
///
/// 而构建本身是可断点续跑的：已入库的文件按路径判重、job 缓存、解析检查点都在盘上。
/// 所以在外面套一层「父进程看门」：子进程被信号打死就把同一条命令再拉起来，
/// 只补没做完的部分。正常报错退出（参数错、磁盘满、源文件变了）不重试，原样透传。
/// 关掉：`PII_GRAPH_NO_SUPERVISE=1`；多试几次：`PII_GRAPH_BUILD_RETRIES=12`。
/// 子进程的退出方式属于「跑着跑着自己死了」还是「正常结束/被用户停掉」。
/// 6=SIGABRT 7=SIGEMT 10=SIGBUS 11=SIGSEGV 都是值得自动续跑的猝死；
/// Ctrl-C（2）和 kill（15）是用户主动停的，不能自作主张再拉起来。
fn is_crash(status: &std::process::ExitStatus) -> Option<i32> {
    #[cfg(unix)]
    let sig: Option<i32> = {
        use std::os::unix::process::ExitStatusExt;
        status.signal()
    };
    #[cfg(not(unix))]
    let sig: Option<i32> = None;
    match sig {
        Some(s) if matches!(s, 6 | 7 | 10 | 11) => Some(s),
        _ => None,
    }
}

/// 从命令行里取 `--db <path>`，用来决定日志与断点目录。取不到就返回 None。
fn db_arg_from_args() -> Option<std::path::PathBuf> {
    let mut it = std::env::args_os().skip(1).peekable();
    while let Some(a) = it.next() {
        let s = a.to_string_lossy().into_owned();
        if s == "--db" {
            return it.next().map(std::path::PathBuf::from);
        }
        if let Some(rest) = s.strip_prefix("--db=") {
            return Some(std::path::PathBuf::from(rest));
        }
    }
    None
}

/// 信号名，日志里比数字好读。
fn signal_name(sig: i32) -> &'static str {
    match sig {
        1 => "SIGHUP（终端/SSH 断开）",
        2 => "SIGINT（Ctrl-C）",
        3 => "SIGQUIT",
        6 => "SIGABRT（malloc abort / panic=abort）",
        7 => "SIGBUS",
        9 => "SIGKILL（强制杀，通常是外部 kill 或系统回收）",
        10 => "SIGUSR1",
        11 => "SIGSEGV",
        13 => "SIGPIPE",
        15 => "SIGTERM（kill / pii-graph stop）",
        _ => "未知信号",
    }
}

/// 父进程收到的终止信号。handler 里只能做最安全的事：记一个数。
static GOT_SIG: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

extern "C" fn on_term_sig(sig: libc::c_int) {
    // 只记第一个，后续不再覆盖（Ctrl-C 之后又来的 SIGHUP 不该改结论）
    let _ = GOT_SIG.compare_exchange(
        0,
        sig,
        std::sync::atomic::Ordering::SeqCst,
        std::sync::atomic::Ordering::SeqCst,
    );
}

/// 装好 SIGINT / SIGTERM / SIGHUP 的处理器。
/// 为什么必须这么做：`Ctrl-C`、关终端、`kill` 都是把信号发给**整个进程组**，
/// 父进程默认动作就是立刻死 —— 于是"进度条停住、一个字都不打印"。
/// 自己截住之后，父进程能转发给子进程、等它退出，再把原因写进日志和终端。
fn install_term_handlers() {
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGINT, on_term_sig as libc::sighandler_t);
        libc::signal(libc::SIGTERM, on_term_sig as libc::sighandler_t);
        libc::signal(libc::SIGHUP, on_term_sig as libc::sighandler_t);
    }
}

/// 把子进程的 stdout/stderr 同时写到终端和 `<db>/build.log`。
/// 长跑几个小时的构建，终端一关就什么都不剩 —— 事后完全查不到"为什么停的"。
fn tee_pumps(
    child: &mut std::process::Child,
    log: Option<std::sync::Arc<std::sync::Mutex<std::fs::File>>>,
) -> Vec<std::thread::JoinHandle<()>> {
    use std::io::{Read, Write};
    let mut handles = Vec::new();
    if let Some(mut out) = child.stdout.take() {
        let log = log.clone();
        handles.push(std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            let mut con = std::io::stdout();
            loop {
                match out.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let _ = con.write_all(&buf[..n]);
                        let _ = con.flush();
                        if let Some(l) = &log {
                            if let Ok(mut f) = l.lock() {
                                let _ = f.write_all(&buf[..n]);
                                let _ = f.flush();
                            }
                        }
                    }
                }
            }
        }));
    }
    if let Some(mut err) = child.stderr.take() {
        let log = log.clone();
        handles.push(std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            let mut con = std::io::stderr();
            loop {
                match err.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let _ = con.write_all(&buf[..n]);
                        let _ = con.flush();
                        if let Some(l) = &log {
                            if let Ok(mut f) = l.lock() {
                                let _ = f.write_all(&buf[..n]);
                                let _ = f.flush();
                            }
                        }
                    }
                }
            }
        }));
    }
    handles
}

/// 轮询等待：200ms 看一次，顺便把父进程收到的终止信号转发给子进程。
/// 不用 `child.wait()` 是因为它在信号到达时只会重试，父进程没机会反应。
fn wait_with_forward(
    child: &mut std::process::Child,
) -> std::io::Result<std::process::ExitStatus> {
    use std::sync::atomic::Ordering;
    let mut forwarded = 0i32;
    loop {
        if let Some(st) = child.try_wait()? {
            return Ok(st);
        }
        let g = GOT_SIG.load(Ordering::SeqCst);
        if g != 0 && forwarded != g {
            forwarded = g;
            #[cfg(unix)]
            unsafe {
                // 转给子进程。SIGINT/SIGTERM 让它走正常退出路径（删半成品 tmp、刷盘）；
                // 实在不走，下一步父进程自己也会退，不会挂着。
                libc::kill(child.id() as libc::pid_t, g);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

fn supervise_build_if_needed() -> anyhow::Result<()> {
    const ENV_CHILD: &str = "PII_GRAPH_BUILD_CHILD";
    if std::env::var_os(ENV_CHILD).is_some() {
        return Ok(());          // 这就是被拉起来的那个子进程，干真正的活
    }
    let off = std::env::var("PII_GRAPH_NO_SUPERVISE")
        .map(|v| matches!(v.as_str(), "1" | "true" | "on" | "yes"))
        .unwrap_or(false);
    if off {
        return Ok(());
    }
    let exe = std::env::current_exe()?;
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let max: u32 = std::env::var("PII_GRAPH_BUILD_RETRIES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(6)
        .clamp(1, 50);

    // 日志落盘：长跑构建必须留痕，否则终端一关就查不到任何东西
    let log_path = db_arg_from_args()
        .map(|db| db.join("build.log"))
        .unwrap_or_else(|| std::path::PathBuf::from("build.log"));
    if let Some(dir) = log_path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .ok()
        .map(|f| std::sync::Arc::new(std::sync::Mutex::new(f)));
    let note = |msg: &str| {
        let ts = std::process::Command::new("date")
            .arg("+%Y-%m-%d %H:%M:%S")
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        let line = format!("[{ts}] {msg}\n");
        if let Some(l) = &log {
            if let Ok(mut f) = l.lock() {
                use std::io::Write;
                let _ = f.write_all(line.as_bytes());
                let _ = f.flush();
            }
        }
    };
    note(&format!(
        "==== build 启动：{} {}",
        exe.display(),
        args.iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ")
    ));

    install_term_handlers();
    for attempt in 1..=max {
        let mut cmd = std::process::Command::new(&exe);
        cmd.args(&args).env(ENV_CHILD, "1");
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());
        let mut child = cmd.spawn()?;
        let pumps = tee_pumps(&mut child, log.clone());
        let status = wait_with_forward(&mut child)?;
        for h in pumps {
            let _ = h.join();
        }
        if status.success() {
            note("==== build 正常结束");
            std::process::exit(0);
        }
        #[cfg(unix)]
        let sig = {
            use std::os::unix::process::ExitStatusExt;
            status.signal()
        };
        #[cfg(not(unix))]
        let sig: Option<i32> = None;
        let code = status.code();

        // 不论什么原因退出，都先留一行明确的结论：以前只有 6/7/10/11 号信号会说话，
        // 被 SIGKILL / SIGTERM / SIGHUP 打死时父进程一声不响地退出 —— 用户只看到进度条停住。
        let why = match (sig, code) {
            (Some(s), _) => format!("被 {} 终止", signal_name(s)),
            (None, Some(c)) => format!("以退出码 {c} 结束"),
            _ => "异常结束".to_string(),
        };
        note(&format!("==== 子进程{why}（第 {attempt}/{max} 次）"));

        // 是我们自己截下了中断信号：这是"用户/系统让我停"，不是崩溃，不能自动续跑
        let interrupted = GOT_SIG.load(std::sync::atomic::Ordering::SeqCst);
        if interrupted != 0 {
            eprintln!(
                "\n⏸  收到 {}：已让它正常收尾，断点与已解析的段都保住了。\n   \
                 接着跑：同一条命令再来一遍即可（会从 {} 继续）。\n   \
                 日志：{}",
                signal_name(interrupted),
                log_path
                    .parent()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| ".".into()),
                log_path.display()
            );
            note(&format!("==== 被 {} 主动中断（不自动续跑）", signal_name(interrupted)));
            std::process::exit(128 + interrupted);
        }

        let Some(sig) = is_crash(&status) else {
            // 不是 6/7/10/11 那几种崩溃（比如被 SIGKILL / SIGTERM / SIGHUP 打死，或者普通报错）。
            // 以前这类退出是一声不响地 exit —— 用户只看到进度条停住，完全不知道发生了什么。
            eprintln!(
                "\n⏹  构建子进程{why}。\n   \
                 已解析的文件、断点缓存都在盘上，重跑同一条命令会从断点继续；\n   \
                 完整输出见日志 {}。",
                log_path.display()
            );
            #[cfg(unix)]
            let exit_code = {
                use std::os::unix::process::ExitStatusExt;
                status
                    .code()
                    .unwrap_or(if let Some(s) = status.signal() { 128 + s } else { 1 })
            };
            #[cfg(not(unix))]
            let exit_code = status.code().unwrap_or(1);
            std::process::exit(exit_code);
        };
        if attempt == max {
            eprintln!(
                "\n✗ 构建子进程连续 {} 次异常终止（信号 {}）。已完成的部分都在盘上，\n  \
                 直接重跑同一条命令就会从断点继续；也可以 `PII_GRAPH_BUILD_RETRIES=20` 让它多试几次。\n  \
                 日志：{}",
                max,
                sig,
                log_path.display()
            );
            std::process::exit(134);
        }
        let backoff = std::time::Duration::from_secs((3u64 * attempt as u64).min(30));
        eprintln!(
            "\n⚠️  构建子进程异常终止（信号 {}）：多半是系统内存 / swap 见底导致的 malloc abort，\n   \
             不是数据问题。已完成的文件与断点都在盘上，{} 秒后自动续跑（第 {}/{} 次）…",
            sig,
            backoff.as_secs(),
            attempt + 1,
            max
        );
        std::thread::sleep(backoff);
    }
    Ok(())
}


/// 目录里有 CURRENT 就是 build 产出的段库。忘加 --seg 时以前的代码会静默打开
/// 一个空的 redb 库，Web 上表现为"查什么都是空的"——所以这里按目录自动识别。
/// 一次 build 的结果摘要（单段 / 分批都走这里）
fn report_build(db: &std::path::Path, st: &seg_db::BuildStats, t0: std::time::Instant) -> Result<()> {
    println!("段已生成：{}（当前代 {}）", db.display(), seg_db::current_stamp(db));
    println!(
        "  记录 {}  实体 [{}]  边 {}",
        st.records,
        st.per_kind.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(", "),
        st.edges
    );
    println!("  读入 {:.2} GB  耗时 {:.1}s", st.bytes_in as f64 / 1e9, t0.elapsed().as_secs_f64());
    println!(
        "  阶段：解析 {:.1}s · 排序+落 run {:.1}s · 归并写段 {:.1}s（{} run）",
        st.t_parse, st.t_sort, st.t_merge, st.runs
    );
    if st.multi_name > 0 || st.multi_id > 0 {
        println!(
            "  ⚠️  含 ≥2 个姓名的记录 {} 条，含 ≥2 个身份证的记录 {} 条（多姓名多为家庭成员/经办人；多身份证多为家庭成员或经办人证件）",
            st.multi_name, st.multi_id
        );
    }
    // 数据在 <db>/<gen-*>/ 里（spool 是排序中间文件，不算）
    let data_dir = seg_db::data_dir(db);
    let size: u64 = std::fs::read_dir(&data_dir)?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_file())
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum();
    println!(
        "  落盘 {:.1} MB（{:.3}× 原文）",
        size as f64 / 1e6,
        size as f64 / st.bytes_in.max(1) as f64
    );
    Ok(())
}

fn is_seg_dir(dir: &std::path::Path) -> bool {
    dir.join(seg_db::CURRENT).exists() || dir.join(parts::PARTS).exists()
}

fn open_graph_store(
    dir: &std::path::Path,
    seg: bool,
) -> anyhow::Result<Box<dyn store::GraphStore>> {
    if seg || is_seg_dir(dir) {
        Ok(Box::new(parts::PartsDb::open(dir)?))
    } else {
        Ok(Box::new(store::Store::open(dir)?))
    }
}

/// 把进程的 fd 软上限抬到硬上限。
/// 段库每个段常驻 6 个字典 + 6 个倒排 + 1 个记录表 ≈ 13 个 fd，13 段就 170 个；
/// 热重载时新旧两套并存会翻倍，macOS 默认软上限 256 必爆（EMFILE -> 「不是段库」误报）。
fn raise_fd_limit() {
    unsafe {
        let mut lim: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) != 0 {
            return;
        }
        if lim.rlim_cur >= lim.rlim_max {
            return;
        }
        let mut want = if lim.rlim_max == libc::RLIM_INFINITY { 65536 } else { lim.rlim_max };
        for _ in 0..5 {
            lim.rlim_cur = want;
            if libc::setrlimit(libc::RLIMIT_NOFILE, &lim) == 0 {
                return;
            }
            if want <= 1024 {
                return;
            }
            want /= 4;
        }
    }
}

fn main() -> Result<()> {
    raise_fd_limit();
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Impls { family } => {
            let want = family.map(|f| f.to_ascii_lowercase());
            println!("{:<10} {:<22} {:<20} {:<4} {}", "格式", "实现", "扩展名", "优先", "说明");
            for s in crate::import::all_impls() {
                if let Some(ref w) = want {
                    if s.family.as_str() != w && s.family.label() != w {
                        continue;
                    }
                }
                let exts = if s.extensions.is_empty() {
                    "(按内容/参数)".to_string()
                } else {
                    s.extensions.join(",")
                };
                println!(
                    "{:<10} {:<22} {:<20} {:<4} {}",
                    s.family.as_str(),
                    s.id,
                    exts,
                    s.priority,
                    s.description
                );
            }
        }
        Cmd::Ingest { db, input, format, only_dmp, pattern, workers, per_disk, ckpt_secs, batch, limit, resume, durable_immediate, reset } => {
            let input = match crate::import::expand_inputs(
                &input,
                &crate::import::dmp_cache_dir(&db),
                only_dmp,
            ) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("❌ {e:#}");
                    return Ok(());
                }
            };
            let batch = if batch == 0 {
                let b = crate::store::auto_batch_rows();
                println!(
                    "批大小：自动 {} 行（页缓存 {} MB）",
                    b,
                    crate::store::cache_mb()
                );
                b
            } else {
                batch
            };
            // 先确认「真的能读到文件」，再决定要不要清库。
            // 否则路径写错或没权限时，--reset 会先把旧库删掉，然后读不到任何东西，白删一次。
            let files = match ingest::collect_files_raw(&input) {
                Ok(f) => f,
                Err(e) => {
                    eprintln!("❌ 遍历输入失败：{e}");
                    eprintln!("   路径：{}", input.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "));
                    eprintln!("   macOS 请确认「系统设置 → 隐私与安全性 → 完全磁盘访问权限」里给了终端/豆包。");
                    eprintln!("   数据库没有被动过：{}", db.display());
                    return Ok(());
                }
            };
            if files.is_empty() {
                eprintln!("❌ 这些路径下一个可解析的文件都没有：");
                for p in &input {
                    eprintln!("     {}", p.display());
                }
                eprintln!("   收的后缀：txt csv tsv psv dsv dat log lst data sql sql.zip vcf vcard xls xlsx xlsm xlsb ods ibd dmp，以及无扩展名文件；");
                eprintln!("   Oracle .dmp 请加 --only-dmp（自动抽取为 TSV 再导入）；具体实现见 src/import 注册表。");
                eprintln!("   先跑一次诊断：pii-graph scan --input <路径>");
                eprintln!("   数据库没有被动过：{}", db.display());
                return Ok(());
            }
            println!("输入确认：{} 个文件", files.len());
            let input_display = std::env::args()
                .skip_while(|a| a != "--input" && a != "-i")
                .skip(1)
                .take_while(|a| !a.starts_with('-'))
                .collect::<Vec<_>>()
                .join(" ");
            if reset && db.exists() {
                std::fs::remove_dir_all(&db)?;
                println!("已清空 {}", db.display());
            }
            let t = std::time::Instant::now();
            let s = ingest::run(ingest::IngestOpts {
                db,
                inputs: input,
                format: parse::Format::parse(&format),
                pattern,
                workers,
                per_disk,
                batch,
                limit,
                resume,
                durable_immediate,
                ckpt_secs,
            })?;
            let el = s.elapsed.as_secs_f64().max(1e-3);
            println!(
                "完成：读到 {} 条，入库 {} 条（重复数据自动丢弃 {} 条），{} 个文件，{} 个错误，{} 个续传，节点 {}，边 {}",
                s.records,
                s.records.saturating_sub(s.dups),
                s.dups,
                s.files,
                s.errors,
                s.resumed_files,
                s.nodes,
                s.edges
            );
            println!(
                "吞吐：{:.1} MB/s · {:.0} 条/秒 · 耗时 {:.1}s",
                s.bytes as f64 / 1e6 / el,
                s.records as f64 / el,
                el
            );
            let _ = t.elapsed();

            if s.records == 0 && s.skipped_files == 0 {
                eprintln!();
                eprintln!("⚠️ 一个文件都读到了，但没有解析出任何记录。");
                eprintln!("   大概率是列没认出来（编码/分隔符/列序不对）。下一步：");
                eprintln!("     pii-graph scan --input {} --limit 20000", input_display);
                eprintln!("   它会打印前几行原文 + 每行切出几个实体，照结果调整 --format 或 --pattern。");
            }
            if s.skipped_files > 0 {
                eprintln!();
                eprintln!(
                    "注意：有 {} 个文件因为断点标记「已完成」被整份跳过。",
                    s.skipped_files
                );
                eprintln!("   如果这些文件当初是用旧版本解析的，库里的数据可能不完整（旧版有过标签漏识别的问题）。");
                eprintln!("   想要确定性的全量结果：加 --reset 从零重建。");
            }
            if !s.empty_files.is_empty() {
                let n = s.empty_files.len();
                eprintln!();
                eprintln!("⚠️ 有 {} 个文件读到 0 条记录（格式没认出来 / 空文件）：", n);
                for (p, size) in s.empty_files.iter().take(40) {
                    let show = p.strip_prefix("ckpt:").unwrap_or(p);
                    eprintln!("     {}  ({:.2} MB)", show, *size as f64 / 1048576.0);
                }
                if n > 40 {
                    eprintln!("     …… 另有 {} 个", n - 40);
                }
                eprintln!("   逐个查：pii-graph scan --input <上面某个文件>");
            }
            if s.records > 0 && s.records == s.dups {
                eprintln!();
                eprintln!("⚠️ 读到的 {} 条全部是重复数据（库里已有），所以新增 0 条。", s.records);
                eprintln!("   如果这不是预期，加 --reset 从空库重建。");
            }
        }
        Cmd::Serve {
            db,
            web,
            port,
            seg,
            no_reload,
            max_fail,
            fail_days,
            attack_days,
            guard_file,
            trust_proxies,
            no_callin,
            callin_db,
            callin_user,
            callin_window,
        } => {
            // 帐号文件放在库旁边，与导入进程互不影响
            let (auth_store, init_pwd) = auth::AuthStore::load_or_init(&db)?;
            if let Some(p) = &init_pwd {
                println!();
                println!("已创建管理员帐号：{}", auth::DEFAULT_ADMIN);
                println!("初始密码：{p}");
                println!(
                    "请尽快修改：pii-graph user passwd --db {} --user {}",
                    db.display(),
                    auth::DEFAULT_ADMIN
                );
                println!("帐号文件：{}", auth_store.path().display());
                println!();
            }
            let auth = std::sync::Arc::new(auth_store);
            // --seg 可以忘，但打开哪个库不能猜错：目录里有 CURRENT 就是段库
            let use_seg = seg || is_seg_dir(&db);
            let mut init_parts = 0usize;
            let mut init_records = 0u64;
            let inner: std::sync::Arc<dyn store::GraphStore> = if use_seg {
                let s = parts::PartsDb::open(&db)?;
                init_parts = s.parts.len();
                init_records = s.records;
                eprintln!(
                    "数据源：段拼装（{} 段 · {} 条记录 · 实体 {:?}）",
                    s.parts.len(),
                    s.records,
                    s.per_kind
                );
                for p in &s.parts {
                    eprintln!("  第 {} 段 {}：{} 条记录", p.no, p.dir_name, p.db.records);
                }
                std::sync::Arc::new(s)
            } else {
                let s = store::Store::open(&db)?;
                eprintln!("数据源：redb 库 {}", db.display());
                std::sync::Arc::new(s)
            };
            let st = std::sync::Arc::new(std::sync::RwLock::new(inner));
            // v2 段是不可变的：build 换个代（gen-xxx）再原子改 CURRENT，这里 2 秒内跟上。
            // 于是「边导入边提供查询」不需要停机，也不会读到写了一半的数据。
            let hot_info = std::sync::Arc::new(std::sync::Mutex::new(api::HotInfo {
                enabled: use_seg && !no_reload,
                parts: init_parts,
                records: init_records,
                loaded_at: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0),
                pending: false,
                error: None,
            }));
            if use_seg && !no_reload {
                let hot = st.clone();
                let root = db.clone();
                let hot_note = hot_info.clone();
                std::thread::spawn(move || {
                    let mut cur = parts::parts_stamp(&root);
                    let mut tries = 0u32;
                    eprintln!("热加载：监视 {}（{} 段）", root.display(), if cur.is_empty() { "扁平布局".to_string() } else { cur.clone() });
                    loop {
                        std::thread::sleep(std::time::Duration::from_secs(2));
                        let now = parts::parts_stamp(&root);
                        if now == cur {
                            continue;
                        }
                        if let Ok(mut h) = hot_note.lock() {
                            h.pending = true;
                        }
                        match parts::PartsDb::open(&root) {
                            Ok(s) => {
                                s.warm_counts_async();
                                let (n, rec, ents) = (s.parts.len(), s.records, s.per_kind);
                                *hot.write().unwrap() = std::sync::Arc::new(s);
                                eprintln!(
                                    "已切到新段清单：{} 段 / {} 条记录 / 实体 {:?}",
                                    n, rec, ents
                                );
                                if let Ok(mut h) = hot_note.lock() {
                                    h.parts = n;
                                    h.records = rec;
                                    h.loaded_at = std::time::SystemTime::now()
                                        .duration_since(std::time::UNIX_EPOCH)
                                        .map(|d| d.as_secs())
                                        .unwrap_or(0);
                                    h.pending = false;
                                    h.error = None;
                                }
                                tries = 0;
                                cur = now;
                            }
                            Err(e) => {
                                // 失败后不能每 2 秒重试一次：每次重试都要重新打开
                                // 整库（13 段 × 13 个 fd），在 fd 紧张时等于把错误放大。
                                // 前 3 次（多半是瞬时 IO/EMFILE）继续试，之后把签名推上去停下，
                                // 等段清单真的再变一次，或重启 serve。
                                tries += 1;
                                eprintln!(
                                    "新段清单装载失败（第 {} 次），继续用旧的：{e}",
                                    tries
                                );
                                if tries >= 3 {
                                    cur = now;
                                    eprintln!(
                                        "  ← 同一次变更重试 3 次都失败，先不再重试；改动段清单或重启 serve 后会重新装载"
                                    );
                                }
                                if let Ok(mut h) = hot_note.lock() {
                                    h.error = Some(e.to_string());
                                    h.pending = true;
                                }
                            }
                        }
                    }
                });
            }
            // 访问防护：真实 IP 解析 + 反爆破 + 攻击特征拉黑
            let trusted = match trust_proxies.as_deref() {
                Some(v) => v
                    .split(',')
                    .filter_map(|x| guard::IpNet::parse(x.trim()))
                    .collect::<Vec<_>>(),
                None => guard::default_trusted(),
            };
            let guard_store = std::sync::Arc::new(guard::Guard::load_at(
                guard_file.clone().unwrap_or_else(|| guard::path_for(&db)),
                max_fail,
                fail_days,
                attack_days,
                trusted.clone(),
            ));
            eprintln!(
                "访问防护：{} 次密码错误封 {} 天 ·攻击特征封 {} · 受信代理 {} 段 · 黑名单 {}",
                guard_store.max_fail(),
                guard_store.fail_days(),
                if guard_store.attack_days() == 0 {
                    "永久".to_string()
                } else {
                    format!("{} 天", guard_store.attack_days())
                },
                trusted.len(),
                guard_store.path().display()
            );
            // 来电联动：本机直连 + 指定帐号才生效，号码只在内存里活 60 秒
            let callin = if no_callin {
                eprintln!("来电联动：已关闭（--no-callin）");
                None
            } else {
                let ci = std::sync::Arc::new(callin::CallIn::new(
                    callin_db.clone().unwrap_or_else(callin::default_db),
                    callin_window,
                ));
                eprintln!(
                    "来电联动：开启（帐号 {} · 窗口 {} 秒 · 仅 127.0.0.1 直连）· {} · {}",
                    callin_user,
                    callin_window,
                    ci.db().display(),
                    ci.probe()
                );
                if ci.probe().contains("完全磁盘访问权限") {
                    eprintln!(
                        "  ← 想用来电联动，需要给这个程序（或启动它的终端）勾选「完全磁盘访问权限」，然后重启 serve"
                    );
                }
                Some(ci)
            };
            let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
            rt.block_on(api::serve(
                st,
                db.clone(),
                web,
                port,
                auth,
                guard_store,
                hot_info.clone(),
                callin,
                callin_user,
            ))?;
        }
        Cmd::Build {
            db,
            input,
            format,
            only_dmp,
            pattern,
            chunk,
            threads,
            stage,
            stage_dir,
            precheck,
            reset,
            job_cache,
            job_cache_gb,
            rescan,
            mem_gb,
            orig,
            resume_merge,
            strict,
            copy_threads,
            phone_segments,
            redo,
            refs_codec,
            part_bytes,
        } => {
            // 看门狗放在最前面：真正的构建跑在子进程里，被信号打死能自动从断点续
            supervise_build_if_needed()?;
            // 并发闸门：普通 build 共享锁（多个不同 input 可同时跑），--reset 独占锁
            // （等所有普通 build 结束后再清库，期间阻止其它 build 进入）。
            std::fs::create_dir_all(&db)?;
            let _build_gate = parts::lock_build_gate(&db, reset)?;
            let input = crate::import::expand_inputs(
                &input,
                &crate::import::dmp_cache_dir(&db),
                only_dmp,
            )?;
            let base = seg_db::BuildOpts {
                dir: db.clone(),
                inputs: input,
                format: parse::Format::parse(&format),
                pattern,
                chunk,
                threads,
                stage: stage::StageMode::parse(&stage)
                    .ok_or_else(|| anyhow::anyhow!("--stage 只接受 auto / on / off"))?,
                stage_dir,
                precheck: !matches!(precheck.as_str(), "off" | "false" | "0" | "no"),
                job_cache,
                job_cache_gb,
                rescan,
                mem_gb,
                ref_run_rows: 0,
                orig,
                resume_merge,
                strict: !matches!(strict.as_str(), "off" | "false" | "0" | "no"),
                copy_threads,
                phone_segments: matches!(phone_segments.as_str(), "on" | "true" | "1" | "yes"),
                redo,
                refs_codec: seg_db::RefCodec::parse(&refs_codec),
            };

            // 分批封段：一次 build 只封一段，全量 800 GB 要等全部解析完才见到数据，
            // 而且中间产物按整份算、磁盘顶不住。按 --part-bytes 切批，每批独立走一遍
            // 「解析 → 排序 → 归并写段 → 登记 PARTS」，跑完一批立刻可查。
            // --part-bytes 0 = 不分批，但**仍然要过一遍已入库判重**：
            // 否则「同一条命令重跑」会把导入过的文件再吃一遍（hits 虚高、白跑几小时）。
            // 用 u64::MAX 当上限，split_by_bytes 自然只切出 1 批。
            let pb: u64 = if part_bytes <= 0.0 {
                u64::MAX
            } else {
                (part_bytes * 1e9).round() as u64
            };
            let batches: Vec<(Vec<std::path::PathBuf>, u64)> = seg_db::plan_batches(&base, pb, reset)?;
            if batches.is_empty() {
                println!("没有待导入的文件：输入都已在这个库里（要重导加 --reset 或 --redo <路径子串>）");
                return Ok(());
            }
            let total = batches.len();
            if total > 1 {
                let sum: u64 = batches.iter().map(|(_, b)| *b).sum();
                let bmax = batches.iter().map(|(_, b)| *b).max().unwrap_or(0);
                println!(
                    "分批封段：共 {} 批 · 约 {} · 每批 ≤ {}（每批独立封成一段，跑完即可查）",
                    total,
                    stage::human_bytes(sum),
                    if part_bytes > 0.0 {
                        stage::human_bytes((part_bytes * 1e9) as u64)
                    } else {
                        "不限".to_string()
                    }
                );
                // 峰值 ≈ 本批中间产物（约 0.5×批）+ 已封好的段（约 0.17×总量）。
                // 批次调小并不无限省磁盘：段本身要留着，这一项跟总量走。
                let est = bmax / 2 + sum * 17 / 100;
                println!(
                    "  预计磁盘峰值上限 ≈ {}（= 本批中间产物约一半 + 已封段约 17% 总量）",
                    stage::human_bytes(est)
                );
                if let Some(free) = sys::free_bytes(&db) {
                    if est > free {
                        println!(
                            "  ⚠️  {} 只剩 {}，可能不够：把 --part-bytes 调小，或分批在别的卷上建",
                            db.display(),
                            stage::human_bytes(free)
                        );
                    } else {
                        println!("  当前可用 {}，够用", stage::human_bytes(free));
                    }
                }
            }
            for (i, (files, bytes)) in batches.iter().enumerate() {
                let mut o = base.clone();
                o.inputs = files.clone();
                if total > 1 {
                    eprintln!(
                        "\n===== 第 {}/{} 批 · {} 个文件 · {} =====",
                        i + 1,
                        total,
                        files.len(),
                        stage::human_bytes(*bytes)
                    );
                }
                let t0 = std::time::Instant::now();
                let st = seg_db::build(&o)?;
                report_build(&db, &st, t0)?;
                // --reset 的语义是"全库只剩这一份"：只在第一批之后清理一次，
                // 否则后面的批次会把前面刚封的段全删掉
                if reset && i == 0 {
                    let freed = seg_db::purge_old_gens(&db)?;
                    let _ = std::fs::remove_file(db.join(parts::PARTS));
                    let _ = parts::register_part(&db, &seg_db::current_stamp(&db), 0);
                    println!("  --reset：已删除旧代与遗留文件，释放 {:.1} MB", freed as f64 / 1e6);
                }
            }
        }
        Cmd::Audit { db, q, records, ents } => {
            audit::run(audit::AuditOpts { db, q, records, ents })?;
        }
        Cmd::Verify { db, sample } => {
            let d = parts::PartsDb::open(&db)?;
            d.verify(sample)?;
        }
        Cmd::Tools { date, input, dry_run } => {
            match date {
                Some(d) => tools::set_times(&tools::SetTimeOpts { date: d, inputs: input, dry_run })?,
                None => {
                    anyhow::bail!(
                        "tools 目前只有一个能力：--date \"YYYY-MM-DD[ HH:MM:SS]\" --input <文件...>（批量改修改时间/创建时间）"
                    );
                }
            }
        }
        Cmd::Scan { input, limit, show } => {
            scan::run(scan::ScanOpts { inputs: input, limit, show })?;
        }
        Cmd::Why { input, text, max, db } => {
            scan::why(scan::WhyOpts { inputs: input, text, max, db })?;
        }
        Cmd::Stop { db } => {
            let pid_file = pid_path(&db);
            let mut pids: Vec<i32> = Vec::new();
            if let Ok(txt) = std::fs::read_to_string(&pid_file) {
                if let Ok(p) = txt.trim().parse::<i32>() {
                    pids.push(p);
                }
            }
            // pid 文件不在（旧版本起的服务）就按命令行找
            if pids.is_empty() {
                let pat = format!("{} serve --db {}", env!("CARGO_PKG_NAME"), db.display());
                if let Ok(out) = std::process::Command::new("pgrep").arg("-f").arg(&pat).output() {
                    for line in String::from_utf8_lossy(&out.stdout).lines() {
                        if let Ok(p) = line.trim().parse::<i32>() {
                            pids.push(p);
                        }
                    }
                }
            }
            if pids.is_empty() {
                println!("没有在跑的服务（{}）", db.display());
                let _ = std::fs::remove_file(&pid_file);
                return Ok(());
            }
            for pid in &pids {
                let _ = std::process::Command::new("kill").arg("-TERM").arg(pid.to_string()).status();
            }
            // 最多等 3 秒，让 redb 正常释放锁
            for _ in 0..30 {
                if !pids.iter().any(|p| alive(*p)) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            for pid in &pids {
                if alive(*pid) {
                    eprintln!("{pid} 3 秒内没响应 TERM，改用 KILL（redb 的锁由内核释放，不会残留）");
                    let _ = std::process::Command::new("kill")
                        .arg("-KILL")
                        .arg(pid.to_string())
                        .stderr(std::process::Stdio::null())
                        .status();
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
            for pid in &pids {
                println!("{} {pid}", if alive(*pid) { "仍在运行" } else { "已停止" });
            }
            let _ = std::fs::remove_file(&pid_file);
        }
        Cmd::User { cmd } => {
            user_cmd(cmd)?;
        }
        Cmd::Files { db, input, show } => {
            let a = seg::audit(&db, &input)?;
            println!("源目录：{} 个文件 · {}", a.input_files, crate::stage::human_bytes(a.input_bytes));
            println!(
                "库里记录：{} 个文件（来自 {} 段）",
                a.ok + a.changed.len() + a.unknown,
                parts::read_parts(&db)?.len().max(1)
            );
            println!("  ✓ 已入库且未见变化：{}", a.ok);
            if a.unknown > 0 {
                println!("  ? 已入库但没记大小（老段）：{}", a.unknown);
            }
            if !a.missing.is_empty() {
                let b: u64 = a.missing.iter().map(|(_, s)| *s).sum();
                println!("  + 尚未入库：{} 个 · {}（下次 build 会自动补）", a.missing.len(), crate::stage::human_bytes(b));
                for (p, sz) in a.missing.iter().take(show) {
                    println!("      {}  {}", crate::stage::human_bytes(*sz), p.display());
                }
                if a.missing.len() > show {
                    println!("      …… 还有 {} 个", a.missing.len() - show);
                }
            }
            if !a.changed.is_empty() {
                println!(
                    "  ✗ 导入后大小变了：{} 个（判重只看路径，build 会跳过；数据是旧的）",
                    a.changed.len()
                );
                for (p, was, now) in a.changed.iter().take(show) {
                    let d = *now as i64 - *was as i64;
                    println!(
                        "      {} → {}（{}{} 字节）  {}",
                        crate::stage::human_bytes(*was),
                        crate::stage::human_bytes(*now),
                        if d >= 0 { "+" } else { "-" },
                        d.abs(),
                        p.display()
                    );
                }
                if a.changed.len() > show {
                    println!("      …… 还有 {} 个", a.changed.len() - show);
                }
            }
            if a.gone > 0 {
                println!("  - 源里已找不到：{} 个（被删或改名；库里的数据还在；不再保留文件名）", a.gone);
                if !a.missing.is_empty() {
                    println!(
                        "      注意：如果「找不到」的只是改了名，重导这份数据会让它的 hits 翻倍（判重只看路径）。"
                    );
                    println!("            要么把文件改回原名，要么 --reset 全量重建。");
                }
            }
            if a.missing.is_empty() && a.changed.is_empty() {
                println!("结论：源目录里的文件都已在库里，且大小一致，没有遗漏。");
            } else {
                if a.missing.is_empty() {
                    println!("结论：没有未入库的文件。");
                } else {
                    println!(
                        "结论：{} 个文件还没入库 —— 直接重跑同一条 build 命令即可补齐（只会导这些）。",
                        a.missing.len()
                    );
                }
                if !a.changed.is_empty() {
                    println!(
                        "      {} 个文件导入后被改过，build 会跳过它们（库里是旧内容）；",
                        a.changed.len()
                    );
                    println!("      要拿到新内容只能 --reset 全量重建，或把它们单独导进一个新库。");
                }
            }
        }
        Cmd::Parts { db, drop, yes } => {
            let list = parts::read_parts(&db)?;
            if list.is_empty() {
                println!("库里没有 {}，只认 CURRENT：{}", parts::PARTS, seg_db::current_stamp(&db));
            } else {
                println!("共 {} 段（按段号顺序）：", list.len());
                let mut tot = 0u64;
                for (no, name) in &list {
                    let d = db.join(name);
                    let sz = seg_db::dir_bytes_pub(&d);
                    let man = std::fs::read_to_string(d.join("manifest.json"))
                        .ok()
                        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok());
                    let recs = man.as_ref().and_then(|m| m.get("records")).and_then(|v| v.as_u64()).unwrap_or(0);
                    tot += sz;
                    println!("  第 {no} 段  {name}  {:>9.1} MB  {} 条记录", sz as f64 / 1e6, recs);
                }
                println!("  合计 {:.1} GB（{} 段）", tot as f64 / 1e9, list.len());
            }
            if let Some(dir) = drop {
                if !list.iter().any(|(_, d)| d == &dir) {
                    anyhow::bail!("清单里没有这一段：{dir}");
                }
                if list.len() <= 1 {
                    anyhow::bail!("只剩一段了，删掉就没数据了；要清空请用 build --reset");
                }
                println!("\n将从段清单移除并删除目录：{}", db.join(&dir).display());
                if !yes {
                    println!("（确认无误后加 --yes 真正执行）");
                } else {
                    parts::drop_part(&db, &dir)?;
                    let freed = seg_db::dir_bytes_pub(&db.join(&dir));
                    std::fs::remove_dir_all(db.join(&dir))?;
                    println!("已删除，释放 {:.1} MB；服务端会在 2 秒内自动切到剩余段", freed as f64 / 1e6);
                }
            }
        }
        Cmd::Scrub { db } => {
            let st = seg::scrub(&db)?;
            println!(
                "隐私清理完成：{} 个段已处理 · 补写 {} 个文件指纹 · 跳过 {} 个（无文件表）",
                st.parts, st.files, st.skipped
            );
            println!("提示：未封段（没有 manifest.json、正在写的那一代）会自动跳过，等它封段后再跑一次即可。");
        }
        Cmd::Repack { db, part, codec, dry_run, jobs, fix_max_rec } => {
            let opts = repack::RepackOpts {
                db: db.clone(),
                parts: part,
                codec: seg_db::RefCodec::parse(&codec),
                dry_run,
                jobs,
                fix_max_rec,
            };
            let stats = repack::run(&opts)?;
            if fix_max_rec {
                // 只修 manifest，没有"记录表合计"可报
                return Ok(());
            }
            let (mut b, mut a) = (0u64, 0u64);
            let mut skipped = 0;
            for st in &stats {
                b += st.before;
                a += st.after;
                if st.skipped {
                    skipped += 1;
                }
            }
            if dry_run {
                println!(
                    "\n干跑：记录表合计 {:.2} GB → 约 {:.2} GB（省 {:.2} GB），没落盘",
                    b as f64 / 1e9,
                    a as f64 / 1e9,
                    (b.saturating_sub(a)) as f64 / 1e9
                );
            } else {
                println!(
                    "\n完成：记录表合计 {:.2} GB → {:.2} GB（省 {:.2} GB）· {} 段已处理 · {} 段本来就是目标编码",
                    b as f64 / 1e9,
                    a as f64 / 1e9,
                    (b.saturating_sub(a)) as f64 / 1e9,
                    stats.len() - skipped,
                    skipped
                );
                println!("提示：正在跑的 serve 仍握着旧 refs.dat 的 fd，重启后才会真正释放那部分磁盘空间。");
            }
        }
        Cmd::Clean { db, part, kinds, dry_run, keep_old, force } => {
            let kinds = clean::CleanOpts::kinds_from(&kinds)?;
            let opts = clean::CleanOpts { db: db.clone(), parts: part, kinds, dry_run, keep_old, force };
            let stats = clean::run(&opts)?;
            let mut drop_keys = [0u64; model::KIND_COUNT];
            for st in &stats {
                for i in 0..model::KIND_COUNT {
                    drop_keys[i] += st.dropped(i);
                }
            }
            if dry_run {
                println!("干跑（没落盘）：");
            }
            for st in &stats {
                if let Some(why) = &st.skipped {
                    println!("  {} · 跳过：{why}", st.part);
                    continue;
                }
                if dry_run {
                    println!(
                        "  {} · 记录 {} · 边 {} · 盘上 {}（干跑只扫字典，倒排/记录表没动）",
                        st.part,
                        st.records_old,
                        st.edges_old,
                        stage::human_bytes(st.bytes_old)
                    );
                } else {
                    println!(
                        "  {} · 记录 {} → {} · 边 {} → {} · 盘上 {} → {} · {:.1}s",
                        st.part,
                        st.records_old,
                        st.records_new,
                        st.edges_old,
                        st.edges_new,
                        stage::human_bytes(st.bytes_old),
                        stage::human_bytes(st.bytes_new.max(st.bytes_old.min(st.bytes_new))),
                        st.secs
                    );
                }
                for (i, k) in model::Kind::ALL.iter().enumerate() {
                    if st.dropped(i) > 0 {
                        println!("      {}：{} → {}（清掉 {}）", k.as_str(), st.keys_old[i], st.keys_new[i], st.dropped(i));
                    }
                }
            }
            let tot: u64 = drop_keys.iter().sum();
            println!(
                "{}：共清掉 {} 个不合格的值",
                if dry_run { "预计" } else { "完成" },
                tot
            );
            for (i, k) in model::Kind::ALL.iter().enumerate() {
                if drop_keys[i] > 0 {
                    println!("  {} {}", k.as_str(), drop_keys[i]);
                }
            }
            if dry_run {
                println!("提示：干跑只扫字典，倒排与记录表没动；去掉 --dry-run 才真正重写并换段。");
            } else {
                println!("提示：段已就地替换，web 无需重启（每 2 秒比对段清单，会自动加载）。");
            }
        }
        Cmd::Stats { db, seg } => {
            let v: serde_json::Value = if seg || is_seg_dir(&db) {
                let s = parts::PartsDb::open(&db)?;
                // 命令行 stats 仍等待统计完成后输出完整结果；HTTP 接口走后台异步刷新
                s.entity_counts_cached()?;
                store::GraphStore::stats(&s)?
            } else {
                let s = store::Store::open(&db)?;
                s.stats()?
            };
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Cmd::Coverage { db, against, top } => {
            coverage(&db, &against, top)?;
        }
        Cmd::Query { db, seg, q, depth, fanout } => {
            let handle: Box<dyn store::GraphStore> = open_graph_store(&db, seg)?;
            let s: &dyn store::GraphStore = handle.as_ref();
            let hits = graph::search(s, &q, None, 10)?;
            if hits.is_empty() {
                println!("没有命中：{q}");
                return Ok(());
            }
            println!("命中 {} 个实体：", hits.len());
            for h in &hits {
                // 邻居数是「有上限的采样值」，抽到上限时用 ≥ 标注
                let mark = if h.has_more && h.deg >= 1200 { "≥" } else { "" };
                println!(
                    "  [{}] {}  记录数={} 邻居={}{} {:?}",
                    h.kind, h.label, h.hits, mark, h.deg, h.deg_by_kind
                );
            }
            let seeds: Vec<u64> = hits.iter().filter_map(|h| graph::unhex(&h.id)).collect();
            let g = graph::subgraph(s, &seeds, depth, fanout, None)?;
            println!("\n子图：{} 个节点 / {} 条边", g.nodes.len(), g.edges.len());
            for n in g.nodes.iter().take(60) {
                println!(
                    "  L{} [{}] {} 记录={} 度数={} 展开={}{}",
                    n.level,
                    n.kind,
                    n.label.chars().take(40).collect::<String>(),
                    n.hits,
                    n.deg,
                    n.children_shown,
                    if n.has_more { " (还有更多)" } else { "" }
                );
            }
        }
        Cmd::Probe { db, id } => {
            let st = crate::store::Store::open(&db)?;
            let nid = u64::from_str_radix(&id, 16)?;
            let r = st.db.begin_read()?;
            let pt = r.open_table(crate::store::POST)?;
            let lo = crate::store::post_chunk_key(nid, 0);
            let hi = crate::store::post_chunk_key(nid, u16::MAX);
            let mut chunks = 0;
            let mut recs = 0;
            for item in pt.range(lo.as_slice()..hi.as_slice())? {
                let (_, v) = item?;
                chunks += 1;
                recs += v.value().len() / 4;
            }
            println!("id={id} 倒排块 {chunks} 记录 {recs}");
            let (deg, capped) = st.deg_of(nid, 500)?;
            println!("deg {:?} capped={}", deg, capped);
        }
        Cmd::Compact { db } => {
            let mut st = crate::store::Store::open(&db)?;
            let before = std::fs::metadata(db.join("graph.redb")).map(|m| m.len()).unwrap_or(0);
            let t0 = std::time::Instant::now();
            st.db.compact()?;
            let after = std::fs::metadata(db.join("graph.redb")).map(|m| m.len()).unwrap_or(0);
            println!(
                "整理完成：{:.1} GB -> {:.1} GB，耗时 {:.0}s",
                before as f64 / 1e9,
                after as f64 / 1e9,
                t0.elapsed().as_secs_f32()
            );
        }
        Cmd::SizeScan { db } => {
            size_scan(&db)?;
        }
        Cmd::ParseRate { input, threads, buf_mb, chunked } => {
            parse_rate(&input, threads, buf_mb, chunked)?;
        }
        Cmd::BenchKv { keys, vlen } => {
            bench_kv(keys, vlen)?;
        }
        Cmd::Dmp { input, out, tables, max_rows, scan, min_ents, show, resume } => {
            let tables: Vec<String> = tables
                .map(|t| {
                    t.split(',')
                        .map(|x| x.trim().to_string())
                        .filter(|x| !x.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            dmp::run(&dmp::DmpOpts { input, out, tables, max_rows, scan, min_ents, show, resume })?;
        }
        Cmd::GenDemo { out, rows, flat, name } => {
            if flat {
                demo::generate_flat(&out, rows, &name)?;
            } else {
                demo::generate(&out, rows)?;
            }
            println!("样本已生成到 {}", out.display());
        }
    }
    Ok(())
}

/// 帐号管理命令行：改密码 / 建号 / 授权 / 列表 / 删除
fn user_cmd(cmd: UserCmd) -> Result<()> {
    match cmd {
        UserCmd::Add { db, user, password, allow } => {
            let (st, init) = auth::AuthStore::load_or_init(&db)?;
            if let Some(p) = init {
                println!("已创建管理员帐号 {}，初始密码：{p}", auth::DEFAULT_ADMIN);
            }
            let pwd = match password {
                Some(p) => p,
                None => prompt_new_password()?,
            };
            let allow = auth::parse_allow(&allow)?;
            let u = st.create(user.trim(), &pwd, &allow)?;
            println!("已创建帐号 {}（允许查询 {} 个号码）", u.name, u.allow.len());
            for a in &u.allow {
                println!("  {a}");
            }
            println!("帐号文件：{}", st.path().display());
        }
        UserCmd::Passwd { db, user, password } => {
            let (st, init) = auth::AuthStore::load_or_init(&db)?;
            if let Some(p) = init {
                println!("已创建管理员帐号 {}，初始密码：{p}", auth::DEFAULT_ADMIN);
            }
            if !st.list().iter().any(|u| u.name == user) {
                anyhow::bail!("帐号不存在：{user}");
            }
            let pwd = match password {
                Some(p) => p,
                None => prompt_new_password()?,
            };
            st.set_password(&user, &pwd)?;
            println!("已修改 {user} 的密码（该帐号此前的登录会话已失效）");
        }
        UserCmd::Allow { db, user, allow } => {
            let (st, init) = auth::AuthStore::load_or_init(&db)?;
            if let Some(p) = init {
                println!("已创建管理员帐号 {}，初始密码：{p}", auth::DEFAULT_ADMIN);
            }
            let allow = auth::parse_allow(&allow)?;
            st.set_allow(&user, &allow)?;
            println!("已更新 {user} 允许查询的号码（{} 个）：", allow.len());
            for a in &allow {
                println!("  {a}");
            }
        }
        UserCmd::List { db } => {
            let (st, init) = auth::AuthStore::load_or_init(&db)?;
            if let Some(p) = init {
                println!("已创建管理员帐号 {}，初始密码：{p}", auth::DEFAULT_ADMIN);
            }
            println!("帐号文件：{}", st.path().display());
            println!("{:<16} {:<6} {:<12} {}", "帐号", "角色", "创建时间(UTC)", "允许查询的号码");
            for u in st.list() {
                let allow = if u.role == auth::ROLE_ADMIN {
                    "全部".to_string()
                } else {
                    u.allow.join(",")
                };
                println!(
                    "{:<16} {:<6} {:<12} {}",
                    u.name,
                    if u.role == auth::ROLE_ADMIN { "管理员" } else { "普通" },
                    u.created,
                    allow
                );
            }
        }
        UserCmd::Del { db, user } => {
            let (st, _) = auth::AuthStore::load_or_init(&db)?;
            st.remove(&user)?;
            println!("已删除帐号：{user}");
        }
    }
    Ok(())
}

fn prompt_new_password() -> Result<String> {
    let a = read_password("新密码（至少 6 位）：")?;
    let b = read_password("再输一次确认：")?;
    if a != b {
        anyhow::bail!("两次输入的密码不一致");
    }
    if a.chars().count() < 6 {
        anyhow::bail!("密码至少 6 位");
    }
    Ok(a)
}

/// 交互式读密码：关闭终端回显，读完恢复
fn read_password(prompt: &str) -> Result<String> {
    use std::io::Write;
    print!("{prompt}");
    std::io::stdout().flush()?;
    let _ = std::process::Command::new("stty")
        .arg("-echo")
        .stderr(std::process::Stdio::null())
        .status();
    let mut line = String::new();
    let r = std::io::stdin().read_line(&mut line);
    let _ = std::process::Command::new("stty")
        .arg("echo")
        .stderr(std::process::Stdio::null())
        .status();
    println!();
    r?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

const BKV: redb::TableDefinition<[u8; 8], &[u8]> = redb::TableDefinition::new("kv");

fn memchr_nl(b: &[u8]) -> Option<usize> {
    b.iter().position(|&c| c == b'\n')
}

/// 每个线程把文件完整跑一遍：只做读、切分、归一化、生成 RawRow，不碰数据库。
/// 换存储引擎前先用它量清楚「解析」这一段的天花板。
fn parse_rate(path: &std::path::Path, threads: usize, buf_mb: usize, chunked: bool) -> anyhow::Result<()> {
    use std::io::BufRead;
    let bytes = std::fs::metadata(path)?.len();
    let rows = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let ents = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let t0 = std::time::Instant::now();
    let mut hs = Vec::new();
    for _ in 0..threads.max(1) {
        let path = path.to_path_buf();
        let rows = rows.clone();
        let ents = ents.clone();
        hs.push(std::thread::spawn(move || -> anyhow::Result<()> {
            let f = std::fs::File::open(&path)?;
            let mut p = crate::parse::delimited::DelimParser::new(None);
            let mut r = 0u64;
            let mut e = 0u64;
            let mut one = |p: &mut crate::parse::delimited::DelimParser,
                           line: &[u8],
                           r: &mut u64,
                           e: &mut u64| {
                if line.is_empty() {
                    return;
                }
                let s = crate::parse::decode_bytes(line);
                let mut rows_v: Vec<crate::model::RawRow> = Vec::new();
                if let Some(row) = p.feed(s.trim_end_matches('\r')) {
                    rows_v.push(row);
                }
                rows_v.extend(p.drain());
                for row in rows_v {
                    *r += 1;
                    *e += row.ents.len() as u64;
                }
            };
            if chunked {
                // 固定大小分块读，块内自己按 \n 切：块尾残留搬到下一块开头。
                let mut f = f;
                let cap = buf_mb.max(1) << 20;
                let mut buf = vec![0u8; cap];
                let mut carry = 0usize;
                loop {
                    use std::io::Read;
                    let n = f.read(&mut buf[carry..])?;
                    if n == 0 {
                        break;
                    }
                    let end = carry + n;
                    let mut start = 0usize;
                    while let Some(pos) = memchr_nl(&buf[start..end]) {
                        one(&mut p, &buf[start..start + pos], &mut r, &mut e);
                        start += pos + 1;
                    }
                    if start > 0 {
                        buf.copy_within(start..end, 0);
                    }
                    carry = end - start;
                    if carry == cap {
                        one(&mut p, &buf[..carry], &mut r, &mut e);
                        carry = 0;
                    }
                }
                if carry > 0 {
                    let tail: Vec<u8> = buf[..carry].to_vec();
                    one(&mut p, &tail, &mut r, &mut e);
                }
            } else {
                let rd = std::io::BufReader::with_capacity(buf_mb.max(1) << 20, f);
                for line in rd.split(b'\n') {
                    let line = line?;
                    one(&mut p, &line, &mut r, &mut e);
                }
            }
            for row in p.finish() {
                r += 1;
                e += row.ents.len() as u64;
            }
            rows.fetch_add(r, std::sync::atomic::Ordering::Relaxed);
            ents.fetch_add(e, std::sync::atomic::Ordering::Relaxed);
            Ok(())
        }));
    }
    for h in hs {
        h.join().unwrap()?;
    }
    let dt = t0.elapsed().as_secs_f64();
    let r = rows.load(std::sync::atomic::Ordering::Relaxed);
    let e = ents.load(std::sync::atomic::Ordering::Relaxed);
    println!(
        "{threads} 线程 × {:.0} MB：{:.0} MB/s 解析 · {:.0} 行/秒 · 每行 {:.1} 实体 · {:.2}s",
        bytes as f64 / 1048576.0,
        bytes as f64 * threads as f64 / 1048576.0 / dt,
        r as f64 / dt,
        e as f64 / r.max(1) as f64,
        dt
    );
    Ok(())
}

fn bench_kv(keys: u64, vlen: usize) -> anyhow::Result<()> {
    use std::time::Instant;
    let dir = std::env::temp_dir().join("pii-kvbench");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    let db = redb::Database::create(dir.join("kv.redb"))?;
    let val = vec![7u8; vlen];
    let t0 = Instant::now();
    let w = db.begin_write()?;
    {
        let mut t = w.open_table(BKV)?;
        for i in 0..keys {
            let h = crate::store::eid(1, 0, &i.to_string());
            t.insert(h.to_be_bytes(), val.as_slice())?;
        }
    }
    w.commit()?;
    let el = t0.elapsed().as_secs_f64();
    let size = std::fs::metadata(dir.join("kv.redb"))?.len();
    println!(
        "裸 redb 随机键 {} 条：{:.2}s = {:.0} 条/s，文件 {:.1} MB（每条 {:.0} B）",
        keys,
        el,
        keys as f64 / el,
        size as f64 / 1e6,
        size as f64 / keys as f64
    );
    Ok(())
}

fn size_scan(dir: &std::path::Path) -> anyhow::Result<()> {
    let s = crate::store::Store::open(dir)?;
    let r = s.db.begin_read()?;
    let mut total = 0u64;
    let mut report: Vec<(String, u64, u64)> = Vec::new();
    macro_rules! scan {
        ($t:expr, $name:expr, $ty:ty) => {{
            let t = r.open_table($t)?;
            let mut n = 0u64;
            let mut b = 0u64;
            for item in t.range::<$ty>(..)? {
                let (k, v) = item?;
                n += 1;
                b += k.value().len() as u64 + v.value().len() as u64;
            }
            total += b;
            report.push(($name.to_string(), n, b));
        }};
    }
    scan!(crate::store::NODES, "nodes", &[u8]);
    {
        let t = r.open_table(crate::store::NODES)?;
        let mut c = 0u64;
        for item in t.range::<&[u8]>(..)? { let _ = item?; c += 1; if c == 1 { println!("nodes 有数据"); } }
        println!("nodes 二次计数 = {}", c);
    }
    scan!(crate::store::REC, "rec", &[u8]);
    scan!(crate::store::POST, "post", &[u8]);
    scan!(crate::store::POSTM, "postm", &[u8]);
    scan!(crate::store::VIDX, "vidx", &str);
    scan!(crate::store::META, "meta", &str);
    println!("{:<8} {:>14} {:>14}", "表", "条目", "净字节");
    for (name, n, b) in &report {
        println!("{:<8} {:>14} {:>12.1} MB", name, n, *b as f64 / 1e6);
    }
    let f = std::fs::metadata(dir.join("graph.redb")).map(|m| m.len()).unwrap_or(0);
    println!("净数据合计 {:.1} MB  文件 {:.1} MB  放大 {:.1}x", total as f64 / 1e6, f as f64 / 1e6, f as f64 / total as f64);
    Ok(())
}

/// pid 文件与库目录同级：./data/db3 -> ./data/db3.pid
fn pid_path(db: &std::path::Path) -> PathBuf {
    let mut p = db.as_os_str().to_owned();
    p.push(".pid");
    PathBuf::from(p)
}

fn alive(pid: i32) -> bool {
    std::process::Command::new("kill")
        .arg("-0")
        .arg(pid.to_string())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// 数据覆盖：列库里的输入文件，并把给定目录里「还没入库」的文件挑出来。
/// 目的：回答「我查不到，是解析丢了，还是这份文件根本没导入」。
fn coverage(db: &std::path::Path, against: &[PathBuf], top: usize) -> Result<()> {
    // 已导入文件指纹（并集：所有已登记段）。只含路径哈希，不含明文文件名。
    let done = seg::imported_files_sized(db)?;
    if done.is_empty() {
        anyhow::bail!(
            "{} 里没有可校验的段（缺 sources.idx，或旧 manifest 也没有文件表）",
            db.display()
        );
    }
    use std::io::Write;
    println!(
        "库：{}（已记录 {} 个已导入文件指纹；不含明文文件名）",
        db.display(),
        done.len()
    );
    let _ = std::io::stdout().flush();

    for dir in against {
        if !dir.exists() {
            println!("\n对照目录 {}：不存在或不可读", dir.display());
            continue;
        }
        let _ = std::io::stdout().flush();
        let mut files: Vec<(PathBuf, u64)> = Vec::new();
        walk_files(dir, &mut files)?;
        // 同名/同内容副本已被 build 去重跳过，这里也按同样规则对齐，避免误报成「没入库」
        let raw_paths: Vec<PathBuf> = files.iter().map(|(p, _)| p.clone()).collect();
        let rank = |p: &std::path::Path| -> i32 {
            if done.contains_key(&seg::path_fp(p)) {
                0
            } else {
                1
            }
        };
        let dd = crate::import::dedup::dedup_files(raw_paths, Some(&rank))?;
        crate::import::dedup::print_report(&dd);
        let kept: std::collections::HashSet<PathBuf> = dd.kept.into_iter().collect();
        files.retain(|(p, _)| kept.contains(p));
        let total_bytes: u64 = files.iter().map(|(_, b)| *b).sum();
        let mut by_ext: std::collections::BTreeMap<String, (usize, u64)> = Default::default();
        let mut missing: Vec<(PathBuf, u64)> = Vec::new();
        let mut seen = 0usize;
        for (p, b) in &files {
            let ext = p
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            let e = by_ext.entry(ext).or_insert((0, 0));
            e.0 += 1;
            e.1 += *b;
            if done.contains_key(&seg::path_fp(p)) {
                seen += 1;
            } else {
                missing.push((p.clone(), *b));
            }
        }
        let miss_bytes: u64 = missing.iter().map(|(_, b)| *b).sum();
        println!("\n对照目录：{}", dir.display());
        println!(
            "  磁盘上 {} 个文件 · {} · 已入库 {} 个 · **未入库 {} 个 · {}**",
            files.len(),
            stage::human_bytes(total_bytes),
            seen,
            missing.len(),
            stage::human_bytes(miss_bytes)
        );
        if !by_ext.is_empty() {
            let mut list: Vec<_> = by_ext.into_iter().collect();
            list.sort_by(|a, b| b.1 .1.cmp(&a.1 .1));
            let s: Vec<String> = list
                .iter()
                .take(6)
                .map(|(k, (n, b))| format!("{}({}) {}", if k.is_empty() { "无后缀" } else { k }, n, stage::human_bytes(*b)))
                .collect();
            println!("  按后缀：{}", s.join(" · "));
        }
        if !missing.is_empty() {
            missing.sort_by(|a, b| b.1.cmp(&a.1));
            println!("  最大的未入库文件：");
            for (p, b) in missing.iter().take(top) {
                let name = p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                let parent = p.parent().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                println!("    {:>10}  {}/{}", stage::human_bytes(*b), parent, name);
            }
            println!(
                "  导入这些文件（已解析过的文件会按 job 缓存跳过）：\n    pii-graph build --db {} --input {} --threads 16",
                db.display(),
                dir.display()
            );
            println!(
                "  ⚠️  每次 build 会新增一段并登记进 PARTS，查询时与旧段并集；\n     重跑上面的命令只会导入「还没入库」的文件（按路径哈希判重），不会重复。"
            );
        }
    }
    Ok(())
}

fn walk_files(dir: &std::path::Path, out: &mut Vec<(PathBuf, u64)>) -> Result<()> {
    let t0 = std::time::Instant::now();
    let mut last = std::time::Instant::now();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let rd = match std::fs::read_dir(&d) {
            Ok(r) => r,
            Err(_) => continue, // 权限不足或网络抖动：跳过，不中断整次统计
        };
        for e in rd.flatten() {
            let p = e.path();
            let md = match std::fs::symlink_metadata(&p) {
                Ok(m) => m,
                Err(_) => continue,
            };
            if md.is_dir() {
                stack.push(p);
            } else if md.is_file() {
                let ext = p
                    .extension()
                    .map(|x| x.to_string_lossy().to_ascii_lowercase())
                    .unwrap_or_default();
                if ext.is_empty() || crate::import::is_supported_extension(&ext) {
                    out.push((p, md.len()));
                }
                if last.elapsed().as_secs() >= 2 {
                    last = std::time::Instant::now();
                    eprintln!("  … 已扫 {} 个文件（{}s）", out.len(), t0.elapsed().as_secs());
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod supervisor_tests {
    use super::is_crash;

    /// 直接构造「被信号打死」的退出状态（wait status 低 7 位即信号号）。
    /// 不 spawn 真进程再 kill：macOS 的 /bin/sleep 会忽略 ABRT/INT/TERM，
    /// 那样测到的是 sleep 的脾气，不是 is_crash 的逻辑。
    #[cfg(unix)]
    fn killed_with(sig: i32) -> std::process::ExitStatus {
        use std::os::unix::process::ExitStatusExt;
        std::process::ExitStatus::from_raw(sig)
    }

    /// 被 SIGABRT（就是 macOS 上那个 malloc abort）/ SIGBUS / SIGSEGV 打死必须判成「猝死」并续跑。
    #[cfg(unix)]
    #[test]
    fn abort_bus_segv_count_as_crash() {
        assert_eq!(is_crash(&killed_with(6)), Some(6));
        assert_eq!(is_crash(&killed_with(10)), Some(10));
        assert_eq!(is_crash(&killed_with(11)), Some(11));
    }

    /// 用户 Ctrl-C / kill 不能被当成崩溃自动重启。
    #[cfg(unix)]
    #[test]
    fn int_and_term_are_not_crash() {
        assert_eq!(is_crash(&killed_with(2)), None);
        assert_eq!(is_crash(&killed_with(15)), None);
    }

    /// 普通报错（参数错、磁盘满）不能重试，退出码要原样透传。
    #[test]
    fn plain_error_is_not_crash() {
        let st = std::process::Command::new("/bin/sh").arg("-c").arg("exit 3").status().unwrap();
        assert_eq!(is_crash(&st), None);
        assert_eq!(st.code(), Some(3));
    }

    /// 正常退出不是崩溃。
    #[test]
    fn success_is_not_crash() {
        let st = std::process::Command::new("/bin/sh").arg("-c").arg("exit 0").status().unwrap();
        assert!(st.success());
        assert_eq!(is_crash(&st), None);
    }

    /// 带子进程标记时看门狗必须直接放行，否则自己拉自己会无限递归。
    #[test]
    fn child_marker_bypasses_supervisor() {
        std::env::set_var("PII_GRAPH_BUILD_CHILD", "1");
        let r = super::supervise_build_if_needed();
        std::env::remove_var("PII_GRAPH_BUILD_CHILD");
        assert!(r.is_ok());
    }
}
