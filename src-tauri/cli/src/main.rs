//! 命令行工具（M1 + M4）：
//!   wiz-cli build-index <data_dir> [--index-dir <dir>]
//!   wiz-cli search <kw> [--folder <path>] [--library-dir <dir>]
//!   wiz-cli peek <guid> [entry]                          读取笔记 zip 内文件（协议链路验证）
//!   wiz-cli verify [--export-all] [--no-bench] [--json] [--out <file>]   M4 全库验收巡检
//!   wiz-cli snapshot [--out <file>]                      源数据快照（T4.2 前置）
//!   wiz-cli snapshot-diff <a.json> <b.json>              两份快照比对（NFR-2）
//!   wiz-cli bench                                          NFR-1 性能基准
//!   wiz-cli export-note <guid> [--html <dest.html>]       单篇导出（默认 zip）
//!   wiz-cli export-folder "<location>" <dest_dir>         按目录批量导出
//!   wiz-cli export-all <dest_dir>                          全库按目录树导出

use std::path::PathBuf;

use zhiluo_lib::export::{ExportContext, ExportReport};
use zhiluo_lib::verify;
use zhiluo_lib::zipserve::ZipService;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(|s| s.as_str()) {
        Some("build-index") => {
            let data_dir = args
                .get(1)
                .filter(|s| !s.starts_with("--"))
                .map(PathBuf::from)
                .or_else(|| flag_value(&args, "--data-dir").map(PathBuf::from))
                .or_else(default_data_dir)
                .unwrap_or_else(|| {
                    eprintln!("未指定数据源目录：用法 wiz-cli build-index <data_dir>，或先在应用内设置数据源");
                    std::process::exit(1);
                });
            let index_dir = flag_value(&args, "--index-dir")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    std::env::var("HOME")
                        .map(|h| PathBuf::from(h).join(".zhiluo"))
                        .unwrap()
                });
            println!("数据源: {}", data_dir.display());
            println!("索引目录: {}", index_dir.display());
            let t0 = std::time::Instant::now();
            match zhiluo_lib::indexer::build_index(&data_dir, &index_dir, &|done, total| {
                eprint!("\r索引进度: {}/{} 篇", done, total);
            }) {
                Ok(r) => {
                    eprintln!();
                    println!("{:#?}", r);
                    if !r.ok {
                        eprintln!("⚠️ 校验报告存在偏离项（见 warnings），请核对源数据或匹配逻辑");
                        std::process::exit(2);
                    }
                    println!("✅ 索引构建完成，耗时 {} ms（目标 ≤ 30000 ms）", t0.elapsed().as_millis());
                }
                Err(e) => {
                    eprintln!("❌ 构建失败: {}", e);
                    std::process::exit(1);
                }
            }
        }
        Some("peek") => {
            let guid = match args.get(1) {
                Some(k) => k.clone(),
                None => {
                    eprintln!("用法: wiz-cli peek <guid> [entry] [--data-dir <path>]");
                    std::process::exit(1);
                }
            };
            let entry = args
                .iter()
                .skip(2)
                .find(|a| !a.starts_with("--"))
                .cloned()
                .unwrap_or_else(|| "index.html".into());
            let data_dir = flag_value(&args, "--data-dir")
                .map(PathBuf::from)
                .or_else(default_data_dir)
                .unwrap_or_else(|| {
                    eprintln!("未找到数据源目录：请先在应用内设置，或用 --data-dir 指定");
                    std::process::exit(1);
                });
            let zs = zhiluo_lib::zipserve::ZipService::new(data_dir.join("notes"));
            match if entry == "index.html" {
                zs.read_index_html(&guid)
            } else {
                zs.read_entry(&guid, &entry)
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .map_err(zhiluo_lib::zipserve::ZipError::from)
            } {
                Ok(html) => {
                    println!("✅ {} bytes\n---- 前 600 字符 ----\n{}", html.len(), &html[..html.len().min(600)]);
                }
                Err(e) => {
                    eprintln!("❌ 读取失败: {:?}", e);
                    std::process::exit(1);
                }
            }
        }
        Some("search") => {
            let kw = match args.get(1) {
                Some(k) => k.clone(),
                None => {
                    eprintln!("用法: wiz-cli search <kw> [--folder <path>] [--library-dir <dir>]");
                    std::process::exit(1);
                }
            };
            // 索引口径（与 rescan / note-fetch / 写路径一致）：默认读**当前库**的派生索引
            // `index-{hash8}.db`（index_file_for_library）；`--index-dir` 是源模式旧逃生口，
            // 显式指定才走 `<dir>/index.db`。遗留 `~/.zhiluo/index.db` 不再作为默认。
            let index_db = match flag_value(&args, "--index-dir") {
                Some(d) => PathBuf::from(d).join("index.db"),
                None => {
                    let lib = flag_value(&args, "--library-dir")
                        .map(PathBuf::from)
                        .or_else(|| {
                            zhiluo_lib::config::load_settings()
                                .library_dir
                                .map(PathBuf::from)
                        })
                        .unwrap_or_else(|| {
                            eprintln!(
                                "未指定笔记库目录：用 --library-dir <dir>，或先在应用内「设置数据目录」"
                            );
                            std::process::exit(1);
                        });
                    let db = zhiluo_lib::config::index_file_for_library(&lib);
                    if !db.is_file() {
                        eprintln!(
                            "❌ 当前库（{}）的派生索引不存在（{}）。\n   请先构建：wiz-cli build-library-index \"{}\"，或在 GUI 内打开一次该库",
                            lib.display(),
                            db.display(),
                            lib.display()
                        );
                        std::process::exit(2);
                    }
                    db
                }
            };
            let folder = flag_value(&args, "--folder");
            match zhiluo_lib::search::search(&index_db, &kw, folder.as_deref()) {
                Ok(resp) => {
                    println!(
                        "检索 \"{}\"：{} 篇笔记 / {} 个附件，耗时 {} ms（目标 ≤ 200 ms）",
                        resp.kw,
                        resp.notes.len(),
                        resp.attachments.len(),
                        resp.elapsed_ms
                    );
                    for n in resp.notes.iter().take(20) {
                        let dup = if n.dup_count > 1 {
                            format!("（另有 {} 篇相同内容）", n.dup_count - 1)
                        } else {
                            String::new()
                        };
                        println!("  [{}] {} @ {} {}", n.guid, n.title, n.location, dup);
                        let plain = n.snippet.replace("<mark>", "«").replace("</mark>", "»");
                        if !plain.is_empty() {
                            println!("      …{}…", plain.replace('\n', " "));
                        }
                    }
                    for a in &resp.attachments {
                        let tag = if a.tier == 0 {
                            "（文件未随导出下载）"
                        } else if a.document_guid.is_none() {
                            "（未关联附件）"
                        } else {
                            ""
                        };
                        println!("  [附件] {} tier={} {}", a.display_name, a.tier, tag);
                    }
                }
                Err(e) => {
                    eprintln!("❌ 检索失败: {}", e);
                    std::process::exit(1);
                }
            }
        }
        Some("verify") => cmd_verify(&args),
        Some("snapshot") => cmd_snapshot(&args),
        Some("snapshot-diff") => cmd_snapshot_diff(&args),
        Some("bench") => cmd_bench(&args),
        Some("export-note") => cmd_export_note(&args),
        Some("export-folder") => cmd_export_folder(&args, false),
        Some("export-all") => cmd_export_folder(&args, true),
        Some("export-zips") => cmd_export_zips(&args),
        Some("build-md-library") => cmd_build_md_library(&args),
        Some("manifest-rebuild") => cmd_manifest_rebuild(&args),
        Some("cloud-test") => cmd_cloud_test(),
        Some("cloud-init") => cmd_cloud_init(&args),
        Some("cloud-sync") => cmd_cloud_sync(&args),
        Some("note-fetch") => cmd_note_fetch(&args),
        Some("history") => cmd_history(&args),
        Some("restore") => cmd_restore(&args),
        Some("rescan") => cmd_rescan(&args),
        Some("cloud-gc") => cmd_cloud_gc(&args),
        Some("trash-gc") => cmd_trash_gc(&args),
        Some("build-library-index") => cmd_build_library_index(&args),
        // 笔记库写入（FR-11 P2 / S1：先在命令行验证，再接 UI）
        Some("save-note") => cmd_save_note(&args),
        Some("rename-note") => cmd_rename_note(&args),
        Some("move-note") => cmd_move_note(&args),
        Some("set-tags") => cmd_set_tags(&args),
        Some("delete-note") => cmd_delete_note(&args),
        Some("restore-note") => cmd_restore_note(&args),
        Some("list-trash") => cmd_list_trash(&args),
        Some("note-info") => cmd_note_info(&args),
        Some("verify-library") => cmd_verify_library(&args),
        Some("md-preview") => cmd_md_preview(&args),
        Some("md-export") => cmd_md_export(&args),
        // ---------- 对象存储同步（新引擎；docs/对象存储开发定稿V2.md） ----------
        Some("obj-config") => cmd_obj_config(&args),
        Some("obj-probe") => cmd_obj_probe(&args),
        Some("obj-sync") => cmd_obj_sync(&args),
        Some("obj-compact") => cmd_obj_compact(&args),
        Some("obj-gc") => cmd_obj_gc(&args),
        Some("obj-rebuild") => cmd_obj_rebuild(&args),
        Some("obj-purge") => cmd_obj_purge(&args),
        Some("create-note") => cmd_create_note(&args),
        Some("init-library") => cmd_init_library(&args),
        // ---------- 病例（索引 / 筛选 / 时间线 / 体检） ----------
        Some("case") => cmd_case(&args),
        _ => {
            eprintln!("知络 CLI");
            eprintln!("  wiz-cli build-index <data_dir> [--index-dir <dir>]   构建派生索引并输出校验报告");
            eprintln!("  wiz-cli search <kw> [--folder <path>] [--library-dir <dir>]   全文检索（≥ 3 字符走 FTS5 trigram；读当前库派生索引）");
            eprintln!("  wiz-cli peek <guid> [entry] [--data-dir <path>]    读取笔记 zip 内文件（协议链路验证）");
            eprintln!("  wiz-cli verify [--export-all] [--no-bench] [--json] [--out <file>]   M4 全库验收巡检");
            eprintln!("  wiz-cli snapshot [--out <file>]                      源数据快照（NFR-2 前置）");
            eprintln!("  wiz-cli snapshot-diff <a.json> <b.json>              快照比对");
            eprintln!("  wiz-cli bench                                        NFR-1 性能基准");
            eprintln!("  wiz-cli export-note <guid> [--html <dest.html>]      单篇导出 zip/自包含 HTML");
            eprintln!("  wiz-cli export-folder \"<location>\" <dest_dir>          按目录批量导出");
            eprintln!("  wiz-cli export-all <dest_dir>                        全库导出（逃生舱）");
            eprintln!("  wiz-cli export-zips <dest_dir> [--folder <location>]         每篇一个 zip（D0：恒 native，无损）");
            eprintln!("  wiz-cli build-md-library <dest_lib_dir> [--folder <location>]  建 md 形态笔记库（§20.3：包内 note.md + index_files/，清单 export_mode=md）");
            eprintln!("  wiz-cli manifest-rebuild <dest_dir>                          重建导出目录清单 export.db（丢失后用）");
            eprintln!("  wiz-cli cloud-test                                   云端连通性自检（读取应用内已存配置与凭据）");
            eprintln!("  wiz-cli cloud-init <export|reader>                   首次初始化（导出端=全量上行；阅读端=全量下行）");
            eprintln!("  wiz-cli cloud-sync <up|down>                         手动同步（上行复用导出缓存，下行 HEAD 比对差量）");
            eprintln!("  wiz-cli note-fetch <guid>                            按需下载的单篇补下（本地已有则零网络）");
            eprintln!("  wiz-cli history <guid> [--limit N]                   列出这篇的内容历史（只 LIST 版本记录，不下正文）");
            eprintln!("  wiz-cli restore <guid> --revision N [--dry-run]      恢复到历史版本（先对齐云端；旧内容备份进 _trash/restore/）");
            eprintln!("  wiz-cli rescan [--guid <guid>] [--deep] [--library-dir <dir>]   本机重扫（size+mtime 两级预筛；--deep 全哈希），只置脏不上行");
            eprintln!("  wiz-cli cloud-gc [--apply] [--history-days 90] [--orphan-days 30]  云端 GC（默认只预检；--apply 才真删）");
            eprintln!("  wiz-cli trash-gc [--days 30]                         清理本地同步根 _trash/ 超期项");
            eprintln!("  wiz-cli build-library-index <library_dir> [--index-db <file>]   构建笔记库派生索引（只读 export.db）");
            eprintln!("  --- 笔记库写入（P2/S1：CLI 先验证，写前建议先冷备）---");
            eprintln!("  wiz-cli note-info <guid> [--library-dir <dir>]                 打印库内该篇的清单行/文件/条目/正文（形态自适应：md 包读 note.md）");
            eprintln!("  wiz-cli save-note <guid> --file <new.md|new.html> [--md|--html]  编辑正文（默认按包内形态自动分派；--md/--html 强制）");
            eprintln!("  wiz-cli rename-note <guid> <new-title>                        重命名（落地文件名随标题变）");
            eprintln!("  wiz-cli move-note <guid> <new-location>                       移动到目录（如 \"/My Notes/\"）");
        eprintln!("  wiz-cli set-tags <guid> \"标签1,标签2\"                          设置标签（整组替换；空串 = 清空）");
            eprintln!("  wiz-cli delete-note <guid>                                    删除 → 移入 _trash/ + 写墓碑（含恢复载荷）");
            eprintln!("  wiz-cli restore-note <guid>                                   从回收站恢复（文件回原路径 + 清单行逐字段还原）");
            eprintln!("  wiz-cli list-trash [--library-dir <dir>]                      列出库回收站（墓碑 + 磁盘实况）");
            eprintln!("  wiz-cli verify-library [--library-dir <dir>] [--deep] [--render]   库自检（--deep 逐篇重算 MD5；--render 逐篇走阅读渲染）");
            eprintln!("  --- Markdown（§20：库内格式改 md 包）---");
            eprintln!("  wiz-cli md-preview <guid> [--zip <path>] [--library-dir <dir>] [--data-dir <dir>] [--html|--doc] [--out <file>] [--stats]");
            eprintln!("                                                       单篇「为知 HTML → Markdown」预览（默认输出 md；--html/--doc 输出渲染结果）；md 包则直取 note.md");
            eprintln!("  wiz-cli md-export <src_dir> <dest_dir> [--limit N]    批量把目录下每篇原生 zip 转成 .md（供人工抽检与回归评估）");
            eprintln!("  --- 病例（索引 / 筛选 / 时间线 / 体检；与 GUI 病例面板同一份实现）---");
            eprintln!("  wiz-cli case list [--library-dir <dir>] [--json] [--patient <名>] [--mer <经 id>]");
            eprintln!("                    [--from <YYYY-MM-DD>] [--to <YYYY-MM-DD>] [--has-rx]   列病例（结构化筛选）");
            eprintln!("  wiz-cli case timeline [--library-dir <dir>] [--json]         按患者分组，组内按日期+诊次升序");
            eprintln!("  wiz-cli case show <病例目录|guid> [--library-dir <dir>] [--json]   单篇完整摘要（处方逐条 + 察经）");
            eprintln!("  wiz-cli case check [--library-dir <dir>]                     体检（坏 case.json / 缺 note.md / 缺 case.json；有问题退出码 2）");
        }
    }
}

// ---------------- M4 子命令 ----------------

/// (数据源目录, 派生索引)；可用 --data-dir / --index-dir 覆盖
fn resolve_dirs(args: &[String]) -> Result<(PathBuf, PathBuf), String> {
    let data_dir = flag_value(args, "--data-dir")
        .map(PathBuf::from)
        .or_else(default_data_dir)
        .ok_or("未指定数据源目录（--data-dir 或先在应用内设置）")?;
    let index_db = flag_value(args, "--index-dir")
        .map(|d| PathBuf::from(d).join("index.db"))
        .unwrap_or_else(|| {
            std::env::var("HOME")
                .map(|h| PathBuf::from(h).join(".zhiluo/index.db"))
                .unwrap()
        });
    if !index_db.is_file() {
        return Err(format!("派生索引不存在：{}（先跑 wiz-cli build-index）", index_db.display()));
    }
    Ok((data_dir, index_db))
}

fn print_report(args: &[String], report: &verify::VerifyReport, text: &str) {
    if args.iter().any(|a| a == "--json") {
        println!("{}", verify::report_json(report));
    } else {
        println!("{text}");
    }
    if let Some(dest) = flag_value(args, "--out") {
        match verify::write_report_files(std::path::Path::new(&dest), report) {
            Ok(paths) => {
                for p in &paths {
                    eprintln!("报告已写入 {}", p.display());
                }
            }
            Err(e) => eprintln!("❌ 写报告失败: {e}"),
        }
    }
}

fn cmd_verify(args: &[String]) {
    let (data_dir, index_db) = match resolve_dirs(args) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("❌ {e}");
            std::process::exit(1);
        }
    };
    let with_bench = !args.iter().any(|a| a == "--no-bench");
    let export_full = args.iter().any(|a| a == "--export-all");
    eprintln!(
        "数据源: {}\n派生索引: {}\n基准: {}  全库导出: {}",
        data_dir.display(),
        index_db.display(),
        if with_bench { "跑" } else { "跳过" },
        export_full
    );
    let report = match verify::run_all(&data_dir, &index_db, with_bench, export_full, &|stage, done, total| {
        if done % 100 == 0 || done == total {
            eprint!("\r{stage}: {}/{} 篇", done, total);
        }
    }) {
        Ok(r) => {
            eprintln!();
            r
        }
        Err(e) => {
            eprintln!("❌ 巡检失败: {e}");
            std::process::exit(1);
        }
    };
    let text = verify::render(&report);
    print_report(args, &report, &text);
    if !report.ok {
        std::process::exit(2);
    }
}

fn cmd_snapshot(args: &[String]) {
    let (data_dir, _) = match resolve_dirs(args) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("❌ {e}");
            std::process::exit(1);
        }
    };
    let snap = match verify::snapshot(&data_dir) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("❌ 快照失败: {e}");
            std::process::exit(1);
        }
    };
    let dest = flag_value(args, "--out")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            std::env::temp_dir().join(format!("wizreader-snapshot-{ts}.json"))
        });
    if let Err(e) = verify::write_snapshot(&dest, &snap) {
        eprintln!("❌ {e}");
        std::process::exit(1);
    }
    println!(
        "✅ 快照 {} 个条目 / {:.1} MB → {}",
        snap.files.len(),
        snap.total_bytes as f64 / 1048576.0,
        dest.display()
    );
}

fn cmd_snapshot_diff(args: &[String]) {
    let (a, b) = match (args.get(1), args.get(2)) {
        (Some(x), Some(y)) => (PathBuf::from(x), PathBuf::from(y)),
        _ => {
            eprintln!("用法: wiz-cli snapshot-diff <before.json> <after.json>");
            std::process::exit(1);
        }
    };
    let sa = match verify::read_snapshot(&a) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("❌ {e}");
            std::process::exit(1);
        }
    };
    let sb = match verify::read_snapshot(&b) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("❌ {e}");
            std::process::exit(1);
        }
    };
    let d = verify::diff(&sa, &sb);
    if d.is_empty() {
        println!("✅ NFR-2 通过：{} 个源文件 mtime + 字节数零变化", sa.files.len());
    } else {
        println!("❌ 源数据被改动 {} 处：", d.len());
        for x in d {
            println!("   · {x}");
        }
        std::process::exit(2);
    }
}

fn cmd_bench(args: &[String]) {
    let (data_dir, index_db) = match resolve_dirs(args) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("❌ {e}");
            std::process::exit(1);
        }
    };
    match verify::bench(&data_dir, &index_db) {
        Ok(b) => {
            for c in &b.checks {
                let mark = if c.passed { "✅" } else { "❌" };
                println!("{mark} [{}] {}：{}（期望 {}）", c.id, c.name, c.actual, c.expected);
            }
            println!(
                "P50={} ms P99={} ms 最大={} ms 索引重建={} ms 索引体积={:.1} MB",
                b.p50_ms, b.p99_ms, b.max_note_ms, b.index_build_ms, b.index_mb
            );
            if !b.checks.iter().all(|c| c.passed) {
                std::process::exit(2);
            }
        }
        Err(e) => {
            eprintln!("❌ 基准跑失败: {e}");
            std::process::exit(1);
        }
    }
}

fn show_report(rep: &ExportReport) {
    println!(
        "✅ 导出完成：{} 篇 / {} 个附件（{} 个附件文件缺失）/ {} 个目录 / 物化代码块 {}，耗时 {} ms",
        rep.notes_exported,
        rep.attachments_exported,
        rep.attachments_missing,
        rep.folders_exported,
        rep.code_blocks_materialized,
        rep.elapsed_ms
    );
    if !rep.skipped.is_empty() {
        println!("⚠️ 跳过 {} 项：", rep.skipped.len());
        for s in rep.skipped.iter().take(20) {
            println!("   · {s}");
        }
    }
}

fn cmd_export_note(args: &[String]) {
    let guid = match args.get(1) {
        Some(g) => g.clone(),
        None => {
            eprintln!("用法: wiz-cli export-note <guid> [--html <dest.html>] [--zip <dest.zip>]");
            std::process::exit(1);
        }
    };
    let (data_dir, index_db) = match resolve_dirs(args) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("❌ {e}");
            std::process::exit(1);
        }
    };
    let ctx = ExportContext::new(data_dir.join("notes"), index_db);
    let atts = match zhiluo_lib::export::note_attachments(&ctx, &guid) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("❌ 读附件清单失败: {e}");
            std::process::exit(1);
        }
    };
    let zip = ZipService::new(data_dir.join("notes"));
    let rep = if let Some(dest) = flag_value(args, "--html") {
        zhiluo_lib::export::export_note_single_html(&ctx, &zip, &guid, &atts, std::path::Path::new(&dest))
    } else {
        let dest = flag_value(args, "--zip").unwrap_or_else(|| {
            let title = zhiluo_lib::export::note_title(&ctx, &guid);
            let safe = zhiluo_lib::extract::sanitize_title(&title);
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join(format!("{safe}.zip"))
                .to_string_lossy()
                .into_owned()
        });
        zhiluo_lib::export::export_note_zip(&ctx, &zip, &guid, &atts, std::path::Path::new(&dest))
    };
    match rep {
        Ok(r) => show_report(&r),
        Err(e) => {
            eprintln!("❌ 导出失败: {e}");
            std::process::exit(1);
        }
    }
}

fn cmd_export_folder(args: &[String], all: bool) {
    let location = if all {
        String::new()
    } else {
        match args.get(1) {
            Some(l) => l.clone(),
            None => {
                eprintln!("用法: wiz-cli export-folder \"/My Notes/\" <dest_dir>");
                std::process::exit(1);
            }
        }
    };
    let dest_idx = if all { 1 } else { 2 };
    let dest = match args.get(dest_idx) {
        Some(d) => PathBuf::from(d),
        None => {
            eprintln!("用法: wiz-cli {} <dest_dir>", if all { "export-all" } else { "export-folder <location>" });
            std::process::exit(1);
        }
    };
    let (data_dir, index_db) = match resolve_dirs(args) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("❌ {e}");
            std::process::exit(1);
        }
    };
    let ctx = ExportContext::new(data_dir.join("notes"), index_db);
    let zip = ZipService::new(data_dir.join("notes"));
    match zhiluo_lib::export::export_folder(&ctx, &zip, &location, &dest, &|done, total| {
        if done % 20 == 0 || done == total {
            eprint!("\r导出进度: {}/{} 篇", done, total);
        }
    }) {
        Ok(r) => {
            eprintln!();
            show_report(&r);
            println!("   → {}", dest.display());
        }
        Err(e) => {
            eprintln!();
            eprintln!("❌ 导出失败: {e}");
            std::process::exit(1);
        }
    }
}

fn cmd_export_zips(args: &[String]) {
    let dest = match args.get(1) {
        Some(d) if !d.starts_with("--") => PathBuf::from(d),
        _ => {
            eprintln!("用法: wiz-cli export-zips <dest_dir> [--folder <location>]");
            std::process::exit(1);
        }
    };
    let location = flag_value(args, "--folder").unwrap_or_default();
    let (data_dir, index_db) = match resolve_dirs(args) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("❌ {e}");
            std::process::exit(1);
        }
    };
    let ctx = ExportContext::new(data_dir.join("notes"), index_db);
    eprintln!(
        "每篇一个 zip → {}（native：源 zip 字节级拷贝，无格式选项）\n范围: {}",
        dest.display(),
        if location.is_empty() { "全库".to_string() } else { location.clone() }
    );
    match zhiluo_lib::export::export_folder_zips(&ctx, &location, &dest, &|done, total| {
        if done % 20 == 0 || done == total {
            eprint!("\r导出进度: {}/{} 篇", done, total);
        }
    }) {
        Ok(r) => {
            eprintln!();
            show_report(&r.report);
            println!(
                "清单 export.db：新增 {} / 重导 {} / 复用 {} / 墓碑 {}（revision {}）",
                r.notes_added,
                r.notes_reexported,
                r.notes_reused,
                r.notes_removed,
                manifest_revision(&dest)
            );
            for w in r.manifest_warnings.iter().take(5) {
                eprintln!("  ⚠ 清单自检：{w}");
            }
            println!("   → {}", dest.display());
        }
        Err(e) => {
            eprintln!();
            eprintln!("❌ 导出失败: {e}");
            std::process::exit(1);
        }
    }
}

/// 建一个 **md 形态的笔记库**（§20.3 / M2）：`<dest_lib_dir>` 下每篇一个 md 包
/// （包内 `note.md` = 源 `index.html` 的 Markdown，其余条目如 `index_files/` **原样搬运**），
/// 并写同步清单 `export.db`（行与 meta 的 `export_mode` 都是 `md`）。
///
/// 这是「导入到我的笔记库」的 CLI 等价物（GUI 那条走同一个 `export_folder_zips_md`），
/// 用途是**在接 UI 之前先把整库跑出来验收**。与 `export-zips` 的差别只有包内正文档名：
/// `index.html`（native，D0 逃生舱）↔ `note.md`（md 库）。落地路径与文件名完全一致。
fn cmd_build_md_library(args: &[String]) {
    let dest = match args.get(1) {
        Some(d) if !d.starts_with("--") => PathBuf::from(d),
        _ => {
            eprintln!("用法: wiz-cli build-md-library <dest_lib_dir> [--folder <location>]");
            std::process::exit(1);
        }
    };
    let location = flag_value(args, "--folder").unwrap_or_default();
    let (data_dir, index_db) = match resolve_dirs(args) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("❌ {e}");
            std::process::exit(1);
        }
    };
    let ctx = ExportContext::new(data_dir.join("notes"), index_db.clone());
    eprintln!(
        "建 md 库 → {}\n范围: {}（包内 note.md + index_files/ 原样；清单 export_mode=md）",
        dest.display(),
        if location.is_empty() { "全库".to_string() } else { location.clone() }
    );
    match zhiluo_lib::export::export_folder_zips_md(&ctx, &location, &dest, &|done, total| {
        if done % 20 == 0 || done == total {
            eprint!("\r转换进度: {}/{} 篇", done, total);
        }
    }) {
        Ok(r) => {
            eprintln!();
            show_report(&r.report);
            println!(
                "清单 export.db：新增 {} / 重导 {} / 复用 {} / 墓碑 {}（revision {}）",
                r.notes_added,
                r.notes_reexported,
                r.notes_reused,
                r.notes_removed,
                manifest_revision(&dest)
            );
            if let Some(md) = &r.md {
                if md.notes == 0 {
                    println!(
                        "Markdown：本轮 0 篇重写（{} 篇全部复用现有 md 包；转换统计只计本轮新转的篇目）",
                        r.notes_reused
                    );
                } else {
                    println!(
                        "Markdown：本轮新转 {} 篇，正文合计 {:.1} MB；代码围栏 {}（其中代码排版表 {}）/ 表格 {} / 摊平布局表 {} / 吞镜像 {}",
                        md.notes,
                        md.md_bytes as f64 / 1_048_576.0,
                        md.code_fences,
                        md.code_tables,
                        md.tables,
                        md.layout_tables,
                        md.mirrors
                    );
                    if r.notes_reused > 0 {
                        println!("     （另有 {} 篇复用现有 md 包，未重写）", r.notes_reused);
                    }
                }
                if md.empty_md > 0 {
                    println!("⚠ 转换后正文为空 {} 篇（源正文本身为空/无可见内容）", md.empty_md);
                    for s in &md.empty_samples {
                        println!("    · {s}");
                    }
                }
            }
            for w in r.manifest_warnings.iter().take(5) {
                eprintln!("  ⚠ 清单自检：{w}");
            }
            println!("   → {}", dest.display());
            // ② 附件入库 + ③ 库索引重建：与 GUI `commands::import_to_library` 的后两步对齐。
            // 少这两步建出来的库是半成品（附件不入库、库索引缺失），故失败即整体失败。
            if let Err(e) = finish_library_import(&dest, &data_dir, &index_db) {
                eprintln!("❌ 导入收尾失败（附件入库/库索引）: {e}");
                std::process::exit(1);
            }
        }
        Err(e) => {
            eprintln!();
            eprintln!("❌ 建库失败: {e}");
            std::process::exit(1);
        }
    }
}

/// `build-md-library` 的后两步，与 GUI `commands::import_to_library` 严格对齐：
///
/// ② 清单 `attachment` 表为空时先从派生索引回填（§5.4 / Q15），再把源附件拷进库根
///    `_attachments/`（文件名取相对源根路径）；
/// ③ 全量重建**库**索引，使刚导入的篇目与附件立刻可检索。
///
/// 只做第一步（`export_folder_zips_md`）的库是半成品：`attachment` 表恒为空、
/// `_attachments/` 不存在 ⇒ 附件既不在库内，也不会被 `cloud-sync up` 带上云。
fn finish_library_import(
    dest: &std::path::Path,
    data_dir: &std::path::Path,
    source_index: &std::path::Path,
) -> Result<(), String> {
    fn count(conn: &rusqlite::Connection, sql: &str) -> i64 {
        conn.query_row(sql, [], |r| r.get(0)).unwrap_or(0)
    }

    // ---- ② 附件：回填清单行（仅在为空时；重复导入不覆盖既有闩/云端键）+ 拷贝文件 ----
    let conn = zhiluo_lib::manifest::open_and_migrate(dest)?;
    if count(&conn, "SELECT count(*) FROM attachment") == 0 {
        for w in
            zhiluo_lib::manifest::populate_attachments_from_index(&conn, source_index, data_dir)?
        {
            eprintln!("  ⚠ 附件清单：{w}");
        }
    }
    let imp = zhiluo_lib::library::import_attachments(dest, data_dir, &conn)?;
    println!(
        "附件（源附件区 → _attachments/）：清单 {} 条（待上行 {}）/ 本轮拷贝 {} / 库内已有 {} / 源缺失 {}",
        count(&conn, "SELECT count(*) FROM attachment"),
        count(&conn, "SELECT count(*) FROM attachment WHERE dirty <> 0"),
        imp.copied,
        imp.skipped,
        imp.missing
    );
    for w in imp.warnings.iter().take(5) {
        eprintln!("  ⚠ {w}");
    }
    drop(conn);

    // ---- ③ 库索引（全量重建，覆盖本次导入的篇目与附件）----
    let resolver = std::sync::Arc::new(zhiluo_lib::library::LibraryResolver::new(
        dest.to_path_buf(),
    )?);
    let index_db = zhiluo_lib::config::index_file_for_library(dest);
    let t0 = std::time::Instant::now();
    let rep = zhiluo_lib::indexer::build_library_index(
        dest,
        resolver,
        &index_db,
        &|done, total| {
            if done % 50 == 0 || done == total {
                eprint!("\r库索引进度: {}/{} 篇", done, total);
            }
        },
    )?;
    eprintln!();
    println!(
        "库索引：{} 篇（源 {}）/ 附件 tier1–4 {}{} / {:.1}s → {}",
        rep.note_count,
        rep.source_note_count,
        rep.tier1 + rep.tier2 + rep.tier3 + rep.tier4,
        if rep.db_missing > 0 {
            format!(" / DB 缺失 {}", rep.db_missing)
        } else {
            String::new()
        },
        t0.elapsed().as_secs_f64(),
        index_db.display()
    );
    if !rep.ok {
        for w in rep.warnings.iter().take(10) {
            eprintln!("  ⚠ {w}");
        }
        return Err(format!("库索引一致性偏离（{} 条 warning）", rep.warnings.len()));
    }
    Ok(())
}

fn cmd_manifest_rebuild(args: &[String]) {
    let dest = match args.get(1) {
        Some(d) if !d.starts_with("--") => PathBuf::from(d),
        _ => {
            eprintln!("用法: wiz-cli manifest-rebuild <dest_dir> [--data-dir <dir>]");
            std::process::exit(1);
        }
    };
    let (data_dir, index_db) = match resolve_dirs(args) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("❌ {e}");
            std::process::exit(1);
        }
    };
    let ctx = ExportContext::new(data_dir.join("notes"), index_db);
    eprintln!("重建清单 → {}（native：以磁盘为准重建）", dest.display());
    // 孤儿收录兜底源：库派生索引（不在/损坏则自动降级为新铸 guid）
    let adopt_index = zhiluo_lib::config::index_file_for_library(&dest);
    match zhiluo_lib::manifest::rebuild(&dest, &ctx, Some(&adopt_index)) {
        Ok(r) => {
            println!("✅ 清单重建完成：{} 行 → {}", r.rows, dest.join("export.db").display());
            for w in &r.warnings {
                eprintln!("  ⚠ {w}");
            }
        }
        Err(e) => {
            eprintln!("❌ 重建失败: {e}");
            std::process::exit(1);
        }
    }
}

/// 读取清单 meta.revision（仅展示用）
fn manifest_revision(dest: &std::path::Path) -> String {
    rusqlite::Connection::open(dest.join("export.db"))
        .ok()
        .and_then(|c| {
            c.query_row("SELECT value FROM meta WHERE key='revision'", [], |r| r.get::<_, String>(0))
                .ok()
        })
        .unwrap_or_else(|| "?".into())
}

// ---------------- 云同步子命令（FR-07 阶段二） ----------------

use zhiluo_lib::config::SyncSettings;
// 注：`ObjectStore` trait 在用到其方法的函数内局部引入（见 cmd_cloud_test），模块级重复引入会告警
use zhiluo_lib::sync::{SyncGuard, SyncReport};

/// 从 settings.json 读云同步配置（凭据从钥匙串取，secret 绝不经命令行）
fn cloud_cfg() -> Result<SyncSettings, String> {
    let s = zhiluo_lib::config::load_settings().sync;
    if !s.enabled {
        return Err("SYNC_DISABLED: 云同步未启用（先在应用内配置并保存）".into());
    }
    if s.credential_user.is_empty() {
        return Err("SYNC_NO_CREDENTIAL: 未存储凭据（先在应用内保存配置）".into());
    }
    Ok(s)
}

fn cloud_store(cfg: &SyncSettings) -> Result<zhiluo_lib::store::S3Store, String> {
    // 测试/CI 逃生通道：ZHILUO_SYNC_SECRET 优先于钥匙串（旧名过渡期回退）。
    // 仅存在于进程环境（不落盘），正式使用仍走钥匙串；GUI 场景不受影响。
    let secret = match zhiluo_lib::config::pick_env(
        std::env::var("ZHILUO_SYNC_SECRET").ok().as_deref(),
        std::env::var("WIZREADER_SYNC_SECRET").ok().as_deref(),
    ) {
        Some(s) => s,
        None => zhiluo_lib::credential::read_secret(&cfg.credential_user)?,
    };
    zhiluo_lib::sync::s3_store_of(cfg, &secret)
}

fn print_sync_report(rep: &SyncReport) {
    match rep.direction.as_str() {
        "up" => println!(
            "✅ 上行完成：上传 {} / 跳过 {} / 超限 {} / 冲突留存 {} / 对齐重试 {} / 覆盖远端版 {} / 清单{}，耗时 {} ms",
            rep.uploaded,
            rep.skipped,
            rep.oversized,
            rep.conflicts,
            rep.retried,
            rep.overwritten_remote,
            if rep.manifest_uploaded { "已传" } else { "未传" },
            rep.elapsed_ms
        ),
        "down" => println!(
            "✅ 下行完成：下载 {} / 移入回收站 {} / 失败 {} / 按需跳过 {}，耗时 {} ms",
            rep.downloaded, rep.trashed, rep.failures.len(), rep.pending, rep.elapsed_ms
        ),
        "none" => println!("✅ 无变更（远端 revision {} ≤ 本地 {}）", rep.remote_revision.unwrap_or(0), rep.local_revision),
        _ => println!("{rep:?}"),
    }
    for f in rep.failures.iter().take(10) {
        eprintln!("  ❌ {}: {}（可重试：{}）", f.key, f.reason, f.retryable);
    }
}

fn progress_cb() -> zhiluo_lib::sync::ProgressFn {
    std::sync::Arc::new(|phase, done, total| {
        if done % 20 == 0 || done == total {
            eprint!("\r{phase}: {done}/{total}");
        }
    })
}

/// cloud-test：读配置 + 钥匙串 → HEAD bucket/清单 + 前缀对象计数 + PUT/GET/DELETE 探测回环
fn cmd_cloud_test() {
    let run = async {
        use zhiluo_lib::store::ObjectStore as _;
        let cfg = cloud_cfg()?;
        let store = cloud_store(&cfg)?;
        let t0 = std::time::Instant::now();
        let manifest_head = store.head(&cfg.cloud_key("manifest.db")).await?;
        let keys = store.list_keys(&cfg.normalized_prefix().to_string()).await?;
        let latency = t0.elapsed().as_millis();
        println!(
            "✅ 连接正常（{} ms）：bucket={} prefix={} 对象数={} 远端清单={}",
            latency,
            cfg.bucket,
            cfg.normalized_prefix(),
            keys.len(),
            match manifest_head {
                Some(h) => format!("存在（revision {}）", h.meta("revision").cloned().unwrap_or_default()),
                None => "不存在（未初始化）".into(),
            }
        );
        // 写链路探测：PUT → 校验 ETag/元数据 → GET 比对 → DELETE，全部走真实 S3 协议
        let probe_key = format!("{}/.probe-{}", cfg.normalized_prefix().trim_end_matches('/'), std::process::id());
        let payload = b"wizreader-cloud-probe".to_vec();
        let md5_hex = {
            use md5::Digest;
            let mut h = md5::Md5::new();
            h.update(&payload);
            h.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>()
        };
        let t1 = std::time::Instant::now();
        let rep = store
            .put_bytes(&probe_key, &payload, &[("probe".into(), "wizreader-cli".into())])
            .await?;
        let put_ms = t1.elapsed().as_millis();
        if rep.hex_md5 != md5_hex {
            return Err(format!("PUT 探测 ETag 不符：{} ≠ {md5_hex}", rep.hex_md5));
        }
        let got = store.get(&probe_key).await?;
        if got != payload {
            return Err("GET 探测内容不一致".into());
        }
        let head = store
            .head(&probe_key)
            .await?
            .ok_or("HEAD 探测对象不存在")?;
        if head.meta("probe") != Some(&"wizreader-cli".to_string()) {
            return Err(format!("HEAD 元数据缺失 probe（got {:?}）", head.metadata));
        }
        store.delete(&probe_key).await?;
        let gone = store.head(&probe_key).await?;
        if gone.is_some() {
            return Err("DELETE 探测后对象仍存在".into());
        }
        println!(
            "✅ 写链路探测通过：PUT({put_ms} ms, {} B) → GET 比对一致 → 元数据回读正常 → DELETE 干净",
            payload.len()
        );

        // —— 条件写探测（§7.1 纵深防御）：服务端**是否真的执行** If-Match / If-None-Match: * ——
        //
        // 为什么要单独探：`sync_up` 的提交点靠它挡住"读—改—写窗口里被第二个写入端插队"。
        // 若服务端不执行条件（有的 S3 兼容实现直接忽略，或对 If-Match 回 501），我方会自动
        // 降级为无条件 PUT —— 同步照常，但这层纵深防御就是**失效的**，必须让用户看见。
        {
            use zhiluo_lib::store::{ConditionalPut, Precondition, ERR_PRECONDITION_UNSUPPORTED};
            let cond_key = format!(
                "{}/.probe-cond-{}",
                cfg.normalized_prefix().trim_end_matches('/'),
                std::process::id()
            );
            if store.head(&cond_key).await?.is_some() {
                store.delete(&cond_key).await?;
            }
            let absent = store
                .put_bytes_if(&cond_key, b"cond-v1", Precondition::Absent, &[])
                .await;
            match absent {
                Ok(ConditionalPut::Written(_)) => {
                    let again = store
                        .put_bytes_if(&cond_key, b"cond-v2", Precondition::Absent, &[])
                        .await;
                    if matches!(again, Ok(ConditionalPut::PreconditionFailed)) {
                        println!("✅ 条件写探测：`If-None-Match: *` 空位可写 / 对象已存在时被拒");
                    } else {
                        println!(
                            "⚠️ 条件写探测：`If-None-Match: *` 覆盖已存在对象**未被拒** —— \
                             该服务端不执行条件写，§7.1 纵深防御失效（同步会自动降级为无条件上传）"
                        );
                    }
                    match store.head(&cond_key).await?.and_then(|h| h.e_tag) {
                        Some(t) => {
                            let wrong = format!("\"{}\"", "0".repeat(32));
                            let bad = store
                                .put_bytes_if(&cond_key, b"cond-v3", Precondition::Match(&wrong), &[])
                                .await;
                            let good = store
                                .put_bytes_if(&cond_key, b"cond-v4", Precondition::Match(&t), &[])
                                .await;
                            let rejected = matches!(&bad, Ok(ConditionalPut::PreconditionFailed));
                            let accepted = matches!(&good, Ok(ConditionalPut::Written(_)));
                            if rejected && accepted {
                                println!(
                                    "✅ 条件写探测：错误 ETag 被 412 拒绝 / 正确 ETag 写入成功\
                                     （If-Match 语义成立 ⇒ §7.1 纵深防御可用）"
                                );
                            } else {
                                println!(
                                    "⚠️ 条件写探测：If-Match 语义不完整（错误 ETag 被拒={rejected} / \
                                     正确 ETag 成功={accepted}）—— 条件写不可依赖，\
                                     同步会自动降级为无条件上传（§7.1 纵深防御失效）"
                                );
                                // 诊断：把两次调用的原始结果打出来（真云排障用；不影响判定）
                                println!("   诊断：错误的 If-Match ⇒ {bad:?}；正确的 If-Match ⇒ {good:?}");
                            }
                        }
                        None => println!(
                            "⚠️ 条件写探测：HEAD 未返回 ETag ⇒ 无法用 If-Match（同步自动降级为无条件上传）"
                        ),
                    }
                }
                Ok(ConditionalPut::PreconditionFailed) => println!(
                    "⚠️ 条件写探测：空位 `If-None-Match: *` 竟被 412（有残留对象？）—— 已跳过 If-Match 探测"
                ),
                Err(e) if e.starts_with(ERR_PRECONDITION_UNSUPPORTED) => println!(
                    "⚠️ 条件写探测：服务端**不支持**条件 PUT（{e}）—— \
                     同步会自动降级为无条件上传（§7.1 纵深防御失效）"
                ),
                Err(e) => return Err(e),
            }
            store.delete(&cond_key).await.ok();
        }
        Ok::<(), String>(())
    };
    if let Err(e) = run_in_blocking(run) {
        eprintln!("❌ {e}");
        std::process::exit(1);
    }
}

/// cloud-init <writer|reader>（旧名 `export` 兼容映射为 `writer`，与设置迁移同口径）
fn cmd_cloud_init(args: &[String]) {
    let raw_role = match args.get(1).map(|s| s.as_str()) {
        Some("export") | Some("writer") | Some("reader") => args[1].clone(),
        _ => {
            eprintln!("用法: wiz-cli cloud-init <writer|reader>（旧名 export = writer）");
            std::process::exit(1);
        }
    };
    let run = async move {
        let cfg = cloud_cfg()?;
        let store = cloud_store(&cfg)?;
        // U1：同步根恒为库根（`cloud_cfg` 只给云参数，根从 settings 取）
        let root = zhiluo_lib::config::load_settings()
            .sync_root()
            .ok_or("SYNC_CONFIG_INVALID: 未设置笔记库目录（同步根即库根）")?;
        let _guard: SyncGuard = match zhiluo_lib::sync::try_acquire(&root)? {
            Some(g) => g,
            None => return Err("SYNC_BUSY: 已有同步任务在执行".into()),
        };
        let p = progress_cb();
        let role = zhiluo_lib::config::canonical_role(&raw_role).to_string();
        let rep = match role.as_str() {
            zhiluo_lib::config::ROLE_WRITER => {
                zhiluo_lib::sync::bootstrap_export(&store, &cfg, &root, p).await?
            }
            _ => zhiluo_lib::sync::bootstrap_reader(&store, &cfg, &root, p).await?,
        };
        print_sync_report(&rep);
        Ok::<(), String>(())
    };
    if let Err(e) = run_in_blocking(run) {
        eprintln!();
        eprintln!("❌ {e}");
        std::process::exit(1);
    }
}

/// cloud-sync <up|down>
fn cmd_cloud_sync(args: &[String]) {
    let direction = match args.get(1).map(|s| s.as_str()) {
        Some("up") | Some("down") => args[1].clone(),
        _ => {
            eprintln!("用法: wiz-cli cloud-sync <up|down>");
            std::process::exit(1);
        }
    };
    let run = async move {
        let cfg = cloud_cfg()?;
        let store = cloud_store(&cfg)?;
        // U4 / R7：只读端不生成本地修改 ⇒ 也没有"上行"这回事（与 `run_sync` 同判据）
        if direction == "up" && zhiluo_lib::config::canonical_role(&cfg.role) == zhiluo_lib::config::ROLE_READER {
            return Err(
                "READER_READONLY: 本机角色为只读端（reader），不支持上行 —— 请在写入端上行".into(),
            );
        }
        // U1：同步根恒为库根
        let root = zhiluo_lib::config::load_settings()
            .sync_root()
            .ok_or("SYNC_CONFIG_INVALID: 未设置笔记库目录（同步根即库根）")?;
        let _guard: SyncGuard = match zhiluo_lib::sync::try_acquire(&root)? {
            Some(g) => g,
            None => return Err("SYNC_BUSY: 已有同步任务在执行".into()),
        };
        let p = progress_cb();
        let rep = if direction == "up" {
            zhiluo_lib::sync::sync_up(&store, &cfg, &root, p).await?
        } else {
            zhiluo_lib::sync::sync_down(&store, &cfg, &root, p).await?
        };
        print_sync_report(&rep);
        Ok::<(), String>(())
    };
    if let Err(e) = run_in_blocking(run) {
        eprintln!();
        eprintln!("❌ {e}");
        std::process::exit(1);
    }
}

/// note-fetch <guid>：**按需下载**的单篇补下 —— "打开一篇"在 CLI 里等价于调它。
///
/// 库根与云配置都取自 `settings.json`（与 `cloud-sync` 同源），故在按需模式的机器上，
/// 它就是把"清单里有、磁盘上没有"的那一篇补齐的入口。幂等：本地已有 ⇒ 零网络直接返回。
fn cmd_note_fetch(args: &[String]) {
    let guid = match args.get(1).filter(|s| !s.starts_with("--")) {
        Some(g) => g.clone(),
        None => {
            eprintln!("用法: wiz-cli note-fetch <guid>（库根与云配置取自 settings.json）");
            std::process::exit(1);
        }
    };
    let run = async move {
        let cfg = cloud_cfg()?;
        let store = cloud_store(&cfg)?;
        let root = zhiluo_lib::config::load_settings()
            .sync_root()
            .ok_or("SYNC_CONFIG_INVALID: 未设置笔记库目录（同步根即库根）")?;
        let _guard: SyncGuard = match zhiluo_lib::sync::try_acquire(&root)? {
            Some(g) => g,
            None => return Err("SYNC_BUSY: 已有同步任务在执行".into()),
        };
        let index_db = zhiluo_lib::config::index_file_for_library(&root);
        let rep =
            zhiluo_lib::sync::fetch_note(Some(&store), &cfg, &root, &index_db, &guid).await?;
        if rep.fetched {
            println!(
                "✅ 已拉取 {}：{} B，随篇附件 {} 个，索引{}",
                rep.guid,
                rep.bytes,
                rep.attachments,
                if rep.index_updated { "已补齐" } else { "未补齐（可重建索引）" }
            );
        } else {
            println!("✅ {} 已在本机（与清单一致），无需下载", rep.guid);
        }
        for w in &rep.warnings {
            eprintln!("  ⚠ {w}");
        }
        Ok::<(), String>(())
    };
    if let Err(e) = run_in_blocking(run) {
        eprintln!();
        eprintln!("❌ {e}");
        std::process::exit(1);
    }
}

/// history <guid> [--limit N]：列出这篇的云端内容历史（只 `LIST`，不下正文）
fn cmd_history(args: &[String]) {
    let guid = match args.get(1).filter(|s| !s.starts_with("--")) {
        Some(g) => g.clone(),
        None => {
            eprintln!("用法: wiz-cli history <guid> [--limit N]");
            std::process::exit(1);
        }
    };
    let limit: Option<usize> = flag_value(args, "--limit").and_then(|v| v.parse().ok());
    let run = async move {
        let cfg = cloud_cfg()?;
        let store = cloud_store(&cfg)?;
        let root = zhiluo_lib::config::load_settings()
            .sync_root()
            .ok_or("SYNC_CONFIG_INVALID: 未设置笔记库目录（同步根即库根）")?;
        let items =
            zhiluo_lib::sync::list_history(&store, &cfg, &root, &guid, limit).await?;
        if items.is_empty() {
            println!("（云端没有这篇的版本记录：可能从未内容提交过，或已过历史保留期）");
            return Ok::<(), String>(());
        }
        println!("{} 的历史（新 → 旧，共 {} 条）：", guid, items.len());
        for h in &items {
            println!(
                "  #{}  {}  记录 {} B  {}{}",
                h.revision,
                h.last_modified.as_deref().unwrap_or("—"),
                h.bytes,
                h.digest,
                if h.is_current { "  ← 当前内容" } else { "" }
            );
        }
        Ok::<(), String>(())
    };
    if let Err(e) = run_in_blocking(run) {
        eprintln!();
        eprintln!("❌ {e}");
        std::process::exit(1);
    }
}

/// restore <guid> --revision N [--dry-run]：恢复到历史版本（走正常提交序，不绕 LWW）
fn cmd_restore(args: &[String]) {
    let guid = match args.get(1).filter(|s| !s.starts_with("--")) {
        Some(g) => g.clone(),
        None => {
            eprintln!("用法: wiz-cli restore <guid> --revision N [--dry-run]");
            std::process::exit(1);
        }
    };
    let Some(revision) = flag_value(args, "--revision").and_then(|v| v.parse::<u64>().ok()) else {
        eprintln!("用法: wiz-cli restore <guid> --revision N [--dry-run]（缺 --revision）");
        std::process::exit(1);
    };
    let dry_run = args.iter().any(|a| a == "--dry-run");
    let run = async move {
        let cfg = cloud_cfg()?;
        let store = cloud_store(&cfg)?;
        let root = zhiluo_lib::config::load_settings()
            .sync_root()
            .ok_or("SYNC_CONFIG_INVALID: 未设置笔记库目录（同步根即库根）")?;
        let _guard: SyncGuard = match zhiluo_lib::sync::try_acquire(&root)? {
            Some(g) => g,
            None => return Err("SYNC_BUSY: 已有同步任务在执行".into()),
        };
        let index_db = zhiluo_lib::config::index_file_for_library(&root);
        let rep = zhiluo_lib::sync::restore_version(
            &store, &cfg, &root, &index_db, &guid, revision, dry_run,
        )
        .await?;
        if rep.already_current {
            println!("✅ 当前内容与提交 #{} 一致，未做任何改动", rep.revision);
        } else if rep.dry_run {
            println!(
                "✅ 预检通过（未写盘）：共 {} 个文件，需写入 {}（{} B），可复用 {}",
                rep.files_total, rep.files_write, rep.bytes_write, rep.files_reuse
            );
        } else {
            println!(
                "✅ 已恢复到 #{}（{}）：写入 {} 个文件（{} B），复用 {}；旧内容备份 {}",
                rep.revision,
                rep.exported_path,
                rep.files_write,
                rep.bytes_write,
                rep.files_reuse,
                rep.backup_rel.as_deref().unwrap_or("（无）")
            );
            println!(
                "   清单{}，索引{}",
                if rep.committed { "已提交（该篇已置脏，下次同步上行）" } else { "未提交" },
                if rep.index_updated { "已刷新" } else { "未刷新（可重建索引）" }
            );
        }
        for w in &rep.warnings {
            eprintln!("  ⚠ {w}");
        }
        Ok::<(), String>(())
    };
    if let Err(e) = run_in_blocking(run) {
        eprintln!();
        eprintln!("❌ {e}");
        std::process::exit(1);
    }
}

/// rescan [--guid <guid>] [--deep] [--library-dir <dir>]：本机重扫（§9.3/§9.4）
///
/// 只改本端清单与 stat 缓存（**不碰云端**）：发现外部改动 → 置 `dirty_data`，
/// 下一轮 `cloud-sync up` 才会把变化提交出去。
fn cmd_rescan(args: &[String]) {
    let lib = flag_value(args, "--library-dir")
        .map(PathBuf::from)
        .or_else(|| zhiluo_lib::config::load_settings().sync_root());
    let Some(lib) = lib else {
        eprintln!("❌ 未设置笔记库目录，或未用 --library-dir 指定");
        std::process::exit(1);
    };
    let guid = flag_value(args, "--guid");
    let deep = args.iter().any(|a| a == "--deep");
    let index_db = zhiluo_lib::config::index_file_for_library(&lib);
    match zhiluo_lib::library::rescan(&lib, Some(&index_db), guid.as_deref(), deep) {
        Ok(rep) => {
            println!(
                "✅ 重扫完成（{}）：{} 篇，变更 {} 篇；新增 {} / 改动 {} / 移除 {} / 仅元信息 {}（重算 md5 {} 个）{}",
                lib.display(),
                rep.notes,
                rep.notes_changed,
                rep.files_added,
                rep.files_changed,
                rep.files_removed,
                rep.files_touched,
                rep.files_hashed,
                if rep.missing_dirs > 0 {
                    format!("；目录缺失 {} 篇", rep.missing_dirs)
                } else {
                    String::new()
                }
            );
            for w in &rep.warnings {
                eprintln!("  ⚠ {w}");
            }
        }
        Err(e) => {
            eprintln!("❌ {e}");
            std::process::exit(1);
        }
    }
}

/// cloud-gc [--apply] [--history-days N] [--orphan-days N] [--max-per-note N]
///
/// 参数缺省时取**设置里的保留策略**（默认历史 7 天 / 单篇 5 版 / 孤儿 7 天）。
/// `--history-days 0` = 关闭历史：版本记录立刻清、旧快照按孤儿期回收。
/// 默认 **预检**；真删要显式 `--apply`（防止手滑一个命令删掉历史）。
fn cmd_cloud_gc(args: &[String]) {
    let apply = args.iter().any(|a| a == "--apply");
    let settings = zhiluo_lib::config::load_settings();
    let history_days: u64 = flag_value(args, "--history-days")
        .and_then(|v| v.parse().ok())
        .unwrap_or(settings.sync.history_days);
    let orphan_days: u64 = flag_value(args, "--orphan-days")
        .and_then(|v| v.parse().ok())
        .unwrap_or(settings.sync.orphan_days);
    let max_per_note: usize = flag_value(args, "--max-per-note")
        .and_then(|v| v.parse().ok())
        .unwrap_or(settings.sync.effective_history_max_per_note());
    let run = async move {
        let cfg = cloud_cfg()?;
        let store = cloud_store(&cfg)?;
        let root = settings
            .sync_root()
            .ok_or("SYNC_CONFIG_INVALID: 未设置笔记库目录（同步根即库根）")?;
        let _guard: SyncGuard = match zhiluo_lib::sync::try_acquire(&root)? {
            Some(g) => g,
            None => return Err("SYNC_BUSY: 已有同步任务在执行".into()),
        };
        let rep = zhiluo_lib::sync::cloud_gc(
            &store,
            &cfg,
            &root,
            history_days,
            orphan_days,
            max_per_note,
            !apply,
        )
        .await?;
        if apply {
            // 刷新启动侧 GC 的节流水位（手动清过就不必开机再 LIST 一遍）
            zhiluo_lib::sync::mark_cloud_gc_done();
        }
        println!(
            "{}：版本记录 {} 条，对象 {} 个；保留对象 {} 个（当前 {} + 历史 {}）；历史 {} 天 / 孤儿 {} 天；耗时 {} ms",
            if rep.dry_run { "🔍 GC 预检（未删任何东西）" } else { "✅ GC 完成" },
            rep.versions_deleted,
            rep.objects_deleted,
            rep.objects_kept,
            rep.live_now,
            rep.live_hist,
            rep.history_days,
            rep.orphan_days,
            rep.elapsed_ms
        );
        for w in &rep.warnings {
            eprintln!("  ⚠ {w}");
        }
        Ok::<(), String>(())
    };
    if let Err(e) = run_in_blocking(run) {
        eprintln!();
        eprintln!("❌ {e}");
        std::process::exit(1);
    }
}

/// trash-gc [--days 30]
fn cmd_trash_gc(args: &[String]) {
    // T7 收口：GC 的根与应用内一致（`Settings::trash_root()`：有库 → 库根，否则旧同步根）
    let s = zhiluo_lib::config::load_settings();
    let Some(root) = s.trash_root() else {
        eprintln!("❌ 未设置笔记库目录（也没有旧同步根），回收站不可用");
        std::process::exit(1);
    };
    let days: u64 = flag_value(args, "--days").and_then(|d| d.parse().ok()).unwrap_or(30);
    match zhiluo_lib::sync::gc_trash(&root, days) {
        Ok(rep) => println!(
            "✅ 回收站清理完成（{}）：删除 {} 项（{:.1} MB），保留 {} 项（保留期 {} 天）",
            root.join("_trash").display(),
            rep.removed,
            rep.bytes as f64 / 1048576.0,
            rep.kept,
            days
        ),
        Err(e) => {
            eprintln!("❌ {e}");
            std::process::exit(1);
        }
    }
}

/// build-library-index <library_dir> [--index-db <file>]
/// 构建笔记库派生索引（只读 export.db + 清单 exported_path 定位 zip，绝不拼路径）
fn cmd_build_library_index(args: &[String]) {
    use std::sync::Arc;
    let lib = args
        .get(1)
        .filter(|s| !s.starts_with("--"))
        .map(PathBuf::from)
        .or_else(|| flag_value(args, "--library-dir").map(PathBuf::from))
        .or_else(|| zhiluo_lib::config::load_settings().library_dir.map(PathBuf::from))
        .unwrap_or_else(|| {
            eprintln!("未指定笔记库目录：用法 wiz-cli build-library-index <library_dir>");
            std::process::exit(1);
        });
    // 准入校验（§3.4）：非 ready 拒绝
    let status = zhiluo_lib::library::validate_library(&lib);
    if status.kind != "ready" {
        let why = if status.reason.is_empty() {
            "无清单/目录为空，请先导入或重建清单".to_string()
        } else {
            status.reason.clone()
        };
        eprintln!("❌ 库不可用（{}）：{}", status.kind, why);
        std::process::exit(2);
    }
    let index_db = flag_value(args, "--index-db")
        .map(PathBuf::from)
        .unwrap_or_else(|| zhiluo_lib::config::index_file_for_library(&lib));
    let resolver = match zhiluo_lib::library::LibraryResolver::new(lib.clone()) {
        Ok(r) => Arc::new(r),
        Err(e) => {
            eprintln!("❌ 打开库清单失败: {e}");
            std::process::exit(1);
        }
    };
    println!("笔记库: {}", lib.display());
    println!("索引文件: {}", index_db.display());
    let t0 = std::time::Instant::now();
    match zhiluo_lib::indexer::build_library_index(&lib, resolver, &index_db, &|done, total| {
        eprint!("\r索引进度: {}/{} 篇", done, total);
    }) {
        Ok(r) => {
            eprintln!();
            println!("{:#?}", r);
            if !r.ok {
                eprintln!("⚠️ 库索引一致性存在偏离（见 warnings）");
                std::process::exit(2);
            }
            println!("✅ 库索引构建完成，耗时 {} ms", t0.elapsed().as_millis());
        }
        Err(e) => {
            eprintln!("❌ 构建失败: {e}");
            std::process::exit(1);
        }
    }
}

// ---------------- 笔记库写入子命令（FR-11 P2 / S1） ----------------
//
// 排序理由（设计文档 §15.3）：写入是第一次真正改动用户数据 —— 先在命令行用**库副本**跑通
// "改完还能读、崩溃不损坏、清单自洽"，再接 UI。

// ---------------- 病例（`case` 子命令组） ----------------
//
// 与前端「结构化筛选 / 患者时间线 / 病例面板」共用 `zhiluo_lib::caseindex`：
// **口径只有一处**。CLI 若自己解析 `case.json`，早晚会出现「GUI 说 5 个穴、CLI 说 3 个」
// 这种查不出来的分歧 —— 而这类分歧在病历上是不能接受的。

/// CJK/全角按 2 列算，用于表格对齐（不引第三方 crate，够用）
fn disp_width(s: &str) -> usize {
    s.chars()
        .map(|c| match c as u32 {
            // 全角/CJK/谚文统一按 2 列（粗略但覆盖病历里的常见字符）
            0x1100..=0x115F | 0x2E80..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF
            | 0xFE30..=0xFE6F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 => 2,
            _ => 1,
        })
        .sum()
}

/// 按显示宽度补空格；超宽则截断加「…」（避免把表格撑开）
fn pad(s: &str, w: usize) -> String {
    let dw = disp_width(s);
    if dw == w {
        return s.to_string();
    }
    if dw < w {
        return format!("{}{}", s, " ".repeat(w - dw));
    }
    let mut out = String::new();
    let mut used = 0usize;
    for c in s.chars() {
        let cw = disp_width(&c.to_string());
        if used + cw > w.saturating_sub(1) {
            break;
        }
        out.push(c);
        used += cw;
    }
    out.push('…');
    out
}

fn print_case_row(c: &zhiluo_lib::caseindex::CaseBrief) {
    println!(
        "{}  {}  {}  {}  {}  {}",
        pad(&c.date, 10),
        pad(&format!("{}诊", c.visit), 4),
        pad(if c.name.is_empty() { "（未命名）" } else { &c.name }, 8),
        pad(if c.primary.is_empty() { "-" } else { &c.primary }, 4),
        pad(&format!("{}/{}", c.n_points, c.n_findings), 7),
        pad(if c.chief.is_empty() { "（无主诉）" } else { &c.chief }, 30),
    );
}

/// `case` 子命令组入口
fn cmd_case(args: &[String]) {
    match args.get(1).map(|s| s.as_str()) {
        Some("list") => cmd_case_list(args),
        Some("show") => cmd_case_show(args),
        Some("timeline") => cmd_case_timeline(args),
        Some("check") => cmd_case_check(args),
        _ => {
            eprintln!("病例子命令：");
            eprintln!("  wiz-cli case list [--library-dir <dir>] [--json] [--patient <名>] [--mer <经 id>]");
            eprintln!("                    [--from <YYYY-MM-DD>] [--to <YYYY-MM-DD>] [--has-rx]");
            eprintln!("  wiz-cli case timeline [--library-dir <dir>] [--json]   按患者分组（组内按日期+诊次升序）");
            eprintln!("  wiz-cli case show <病例目录|guid> [--library-dir <dir>] [--json]");
            eprintln!("  wiz-cli case check [--library-dir <dir>]                体检：坏 case.json / 缺 note.md / 缺 case.json");
        }
    }
}

fn case_scan(lib: &std::path::Path) -> zhiluo_lib::caseindex::CaseScan {
    match zhiluo_lib::caseindex::scan(lib, None) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("❌ 扫描病例失败: {e}");
            std::process::exit(1);
        }
    }
}

fn cmd_case_list(args: &[String]) {
    let lib = library_dir_arg(args);
    let scan = case_scan(&lib);
    let patient = flag_value(args, "--patient").unwrap_or_default();
    let mer = flag_value(args, "--mer").unwrap_or_default();
    let from = flag_value(args, "--from").unwrap_or_default();
    let to = flag_value(args, "--to").unwrap_or_default();
    let has_rx = args.iter().any(|a| a == "--has-rx");

    let rows: Vec<&zhiluo_lib::caseindex::CaseBrief> = scan
        .cases
        .iter()
        .filter(|c| {
            (patient.is_empty() || c.name.contains(&patient))
                && (mer.is_empty() || c.primary == mer || c.secondary.iter().any(|x| x == &mer))
                && (from.is_empty() || c.date.as_str() >= from.as_str())
                && (to.is_empty() || c.date.as_str() <= to.as_str())
                && (!has_rx || c.n_points > 0)
        })
        .collect();

    if args.iter().any(|a| a == "--json") {
        let payload = serde_json::json!({ "cases": rows, "issues": scan.issues });
        match serde_json::to_string_pretty(&payload) {
            Ok(s) => println!("{s}"),
            Err(e) => eprintln!("❌ 序列化失败: {e}"),
        }
        return;
    }

    if rows.is_empty() {
        println!("（没有匹配的病例）库内共 {} 篇，问题 {} 条", scan.cases.len(), scan.issues.len());
        return;
    }
    println!(
        "{}  {}  {}  {}  {}  {}",
        pad("就诊日期", 10),
        pad("诊次", 4),
        pad("患者", 8),
        pad("主经", 4),
        pad("穴/阳性", 7),
        pad("主诉", 30)
    );
    println!("{}", "-".repeat(74));
    for c in &rows {
        print_case_row(c);
    }
    println!("{}", "-".repeat(74));
    println!("共 {} 篇（库内 {} 篇，问题 {} 条）", rows.len(), scan.cases.len(), scan.issues.len());
    if !scan.issues.is_empty() {
        println!("用 `wiz-cli case check` 查看问题明细");
    }
}

fn cmd_case_timeline(args: &[String]) {
    let lib = library_dir_arg(args);
    let scan = case_scan(&lib);
    let groups = &scan.timeline;
    if args.iter().any(|a| a == "--json") {
        match serde_json::to_string_pretty(groups) {
            Ok(s) => println!("{s}"),
            Err(e) => eprintln!("❌ 序列化失败: {e}"),
        }
        return;
    }
    if groups.is_empty() {
        println!("（库内还没有病例）");
        return;
    }
    for g in groups {
        println!("\n■ {}（{} 诊）", g.patient, g.visits.len());
        let mut prev_n = 0i64;
        for c in &g.visits {
            // 诊间变化：与前一次相比，处方增减
            let delta = if prev_n == 0 {
                String::new()
            } else {
                let d = c.n_points as i64 - prev_n;
                if d == 0 {
                    "  处方同前".to_string()
                } else if d > 0 {
                    format!("  处方 +{d}")
                } else {
                    format!("  处方 {d}")
                }
            };
            let vas = if c.vas_before > 0 || c.vas_after > 0 {
                format!("  VAS {}→{}", c.vas_before, c.vas_after)
            } else {
                String::new()
            };
            println!(
                "  {} 第{}诊  {}{}{}",
                c.date,
                c.visit,
                if c.chief.is_empty() { "（无主诉）" } else { &c.chief },
                vas,
                delta
            );
            prev_n = c.n_points as i64;
        }
    }
}

fn cmd_case_show(args: &[String]) {
    let target = match args.get(2) {
        Some(t) if !t.starts_with("--") => t.clone(),
        _ => {
            eprintln!("用法: wiz-cli case show <病例目录|guid> [--library-dir <dir>] [--json]");
            std::process::exit(1);
        }
    };
    // 目录优先（CLI 要能对着一份拷贝的库跑）；不是目录再当 guid 解析
    let as_dir = PathBuf::from(&target);
    let dir = if as_dir.join(zhiluo_lib::caseindex::CASE_FILE).is_file() {
        as_dir
    } else {
        let lib = library_dir_arg(args);
        match zhiluo_lib::caseindex::dir_of_guid(&lib, &target) {
            Some(d) => d,
            None => {
                eprintln!("❌ 既不是含 case.json 的目录，也不是库内已有 guid: {target}");
                std::process::exit(1);
            }
        }
    };
    let det = match zhiluo_lib::caseindex::read_detail(&dir) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("❌ {e}");
            std::process::exit(1);
        }
    };
    if args.iter().any(|a| a == "--json") {
        match serde_json::to_string_pretty(&det) {
            Ok(s) => println!("{s}"),
            Err(e) => eprintln!("❌ 序列化失败: {e}"),
        }
        return;
    }
    let b = &det.brief;
    println!("病例：{}", b.title);
    println!("目录：{}", b.dir);
    println!(
        "患者：{}  {}{}",
        if b.name.is_empty() { "（未命名）" } else { &b.name },
        b.gender,
        if b.age.trim().is_empty() { String::new() } else { format!(" {}岁", b.age) }
    );
    println!("就诊：{} 第{}诊  医师：{}", b.date, b.visit, if b.doctor.is_empty() { "-" } else { &b.doctor });
    println!(
        "主诉：{}{}{}{}",
        b.chief,
        if b.region.is_empty() { String::new() } else { format!("｜分区 {}", b.region) },
        if b.side.is_empty() { String::new() } else { format!("｜{}", b.side) },
        if b.duration.is_empty() { String::new() } else { format!("｜{}", b.duration) }
    );
    println!(
        "辨经：主 {}｜次 {}｜层次 {}｜病性 {}",
        if b.primary.is_empty() { "-" } else { &b.primary },
        if b.secondary.is_empty() { "-".into() } else { b.secondary.join("、") },
        if det.layer.is_empty() { "-" } else { &det.layer },
        if b.natures.is_empty() { "-".into() } else { b.natures.join("、") }
    );
    if !det.mechanism.is_empty() {
        println!("病机：{}", det.mechanism);
    }
    println!(
        "诊断：中医 {}｜西医 {}",
        if b.dx_tcm.is_empty() { "-" } else { &b.dx_tcm },
        if det.dx_west.is_empty() { "-" } else { &det.dx_west }
    );
    if !det.principle.is_empty() {
        println!("治则：{}", det.principle);
    }
    println!("处方：{} 穴", det.points.len());
    for (i, p) in det.points.iter().enumerate() {
        println!(
            "  {}. {} {:<6} {} {}{}",
            i + 1,
            p.name,
            p.code,
            p.mer,
            p.role,
            if p.rationale.is_empty() { String::new() } else { format!("｜{}", p.rationale) }
        );
    }
    if !det.combos.is_empty() {
        println!("配穴法：{}", det.combos.join("、"));
    }
    println!("察经阳性反应：{} 条", det.findings.len());
    for f in &det.findings {
        println!(
            "  - {}（{}）{}{}",
            f.point,
            f.mer,
            f.types.join("·"),
            if f.note.is_empty() { String::new() } else { format!("｜{}", f.note) }
        );
    }
    println!("VAS：{} → {}", b.vas_before, b.vas_after);
    println!("正文：{}", if b.has_body { "note.md 存在" } else { "⚠️ 缺 note.md" });
}

fn cmd_case_check(args: &[String]) {
    let lib = library_dir_arg(args);
    let scan = case_scan(&lib);
    println!("库：{}", lib.display());
    println!("病例根：{}", zhiluo_lib::caseindex::root_dir(&lib, None).display());
    println!("病例 {} 篇，问题 {} 条", scan.cases.len(), scan.issues.len());
    if scan.issues.is_empty() {
        println!("✅ 没有发现问题");
        return;
    }
    println!("\n按类型：");
    let mut kinds: std::collections::BTreeMap<&str, usize> = Default::default();
    for i in &scan.issues {
        *kinds.entry(i.kind.as_str()).or_default() += 1;
    }
    for (k, n) in &kinds {
        println!("  {k}: {n}");
    }
    println!("\n明细：");
    for i in &scan.issues {
        println!("  [{}] {}\n        {}（{}）", i.kind, case_issue_hint(&i.kind), i.detail, i.dir);
    }
    // 退出码 2 = 有问题（与 verify 的口径一致：0 干净 / 1 出错 / 2 有偏离）
    std::process::exit(2);
}

/// 问题码 → 人话（码本身是给脚本判的，别改；这里只负责打印）
fn case_issue_hint(kind: &str) -> &'static str {
    match kind {
        "case-json-missing" => "病例目录里没有 case.json",
        "case-json-invalid" => "case.json 不是合法 JSON（多半是手工改坏了）",
        "case-json-unreadable" => "case.json 读不出来（权限/占用）",
        "note-md-missing" => "缺 note.md，阅读器里看不到这篇",
        "unsafe-path" => "清单里的 exported_path 越出库根",
        _ => "未知问题",
    }
}

fn library_dir_arg(args: &[String]) -> PathBuf {
    flag_value(args, "--library-dir")
        .map(PathBuf::from)
        .or_else(|| zhiluo_lib::config::load_settings().library_dir.map(PathBuf::from))
        .unwrap_or_else(|| {
            eprintln!("未指定笔记库目录：用 --library-dir <dir>，或先在应用内「设置数据目录」");
            std::process::exit(1);
        })
}

fn library_index_db_arg(args: &[String], lib: &std::path::Path) -> PathBuf {
    flag_value(args, "--index-db")
        .map(PathBuf::from)
        .unwrap_or_else(|| zhiluo_lib::config::index_file_for_library(lib))
}

/// 写操作统一出口：准入自检 → 执行 → 报告（错误码原样透传，退出码 1/2）
fn run_write<F>(lib: &std::path::Path, op: &str, f: F)
where
    F: FnOnce() -> Result<zhiluo_lib::library::NoteWriteReport, String>,
{
    let status = zhiluo_lib::library::validate_library(lib);
    if status.kind != "ready" {
        eprintln!("❌ 库不可用（{}）：{}", status.kind, status.reason);
        std::process::exit(2);
    }
    match f() {
        Ok(rep) => {
            // delete 后行已移入墓碑，没有行级 revision —— 显示「—」而不是 0（0 会被误读成"没写成"）
            let rev = if rep.op == "delete" {
                "—（行已入墓碑）".to_string()
            } else {
                rep.revision.to_string()
            };
            println!(
                "✅ {op} 完成：{} → {}\n   {} B / md5 {} / data_modified {} / 行 rev {} / 清单 rev {}",
                rep.guid,
                rep.exported_path,
                rep.exported_size,
                rep.exported_md5,
                rep.data_modified,
                rev,
                rep.manifest_revision
            );
            if !rep.index_updated {
                eprintln!("  ⚠ 派生索引未同步（需跑 build-library-index 重建）");
            }
            for w in &rep.warnings {
                eprintln!("  ⚠ {w}");
            }
        }
        Err(e) => {
            eprintln!("❌ {op} 失败: {e}");
            std::process::exit(1);
        }
    }
}

/// note-info <guid>：写出前后核对用的"现场快照"（清单行 + 磁盘 + zip 条目 + 正文长度）
fn cmd_note_info(args: &[String]) {
    let guid = match args.get(1) {
        Some(g) if !g.starts_with("--") => g.clone(),
        _ => {
            eprintln!("用法: wiz-cli note-info <guid> [--library-dir <dir>] [--entries]");
            std::process::exit(1);
        }
    };
    let lib = library_dir_arg(args);
    let inner = guid.trim_matches(['{', '}']).to_string();
    let uri = {
        let db = lib.join("export.db");
        format!("file:{}?mode=ro", zhiluo_lib::indexer::url_encode_path(&db))
    };
    let conn = match rusqlite::Connection::open_with_flags(
        &uri,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    ) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("❌ 打开库清单失败: {e}");
            std::process::exit(1);
        }
    };
    let row: Result<(String, String, String, String, i64, String, String), rusqlite::Error> = conn.query_row(
        "SELECT title, location, exported_path, data_modified, exported_size, exported_md5, exported_at
         FROM note WHERE guid = ?1",
        [&inner],
        |r| {
            Ok((
                r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?,
            ))
        },
    );
    // v2 清单无 revision 列（写路径首次写入时才迁移到 v3）→ 读不到就显示 "?"
    let row_rev: Option<i64> = conn
        .query_row("SELECT revision FROM note WHERE guid = ?1", [&inner], |r| r.get(0))
        .ok();
    let (title, location, rel, dmod, size, md5, exp_at) = match row {
        Ok(v) => v,
        Err(rusqlite::Error::QueryReturnedNoRows) => {
            // 可能在墓碑里（已删除）
            let tomb: Option<(String, String, String)> = conn
                .query_row(
                    "SELECT last_path, removed_at, ifnull(title,'') FROM deleted WHERE guid = ?1",
                    [&inner],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .ok();
            match tomb {
                Some((lp, ra, t)) => {
                    println!("🗑 该篇已在墓碑（deleted）：{t}\n   last_path={lp}\n   removed_at={ra}");
                    println!("   回收站: {}", lib.join("_trash").display());
                }
                None => {
                    eprintln!("❌ 清单中无此 guid: {inner}");
                    std::process::exit(2);
                }
            }
            return;
        }
        Err(e) => {
            eprintln!("❌ 查清单失败: {e}");
            std::process::exit(1);
        }
    };
    let path = lib.join(&rel);
    println!("guid        : {inner}");
    println!("title       : {title}");
    println!("location    : {location}");
    println!("exported    : {rel}");
    println!("data_modif  : {dmod}   exported_at: {exp_at}   行 rev: {}", match row_rev {
        Some(v) => v.to_string(),
        None => "?（v2 清单未迁移，写入后自动补列）".into(),
    });
    println!("清单 size   : {size}");
    println!("清单 md5    : {md5}");
    // 标签（note_tag）：一次读全部，缺表（v5 只读老库）时按"无"处理
    match zhiluo_lib::manifest::load_note_tags(&conn, &inner) {
        Ok(t) if t.is_empty() => println!("标签        : （无）"),
        Ok(t) => println!("标签        : {}", t.join(", ")),
        Err(e) => println!("标签        : 读取失败（{e}）"),
    }
    match std::fs::metadata(&path) {
        Ok(m) => println!("磁盘 size   : {}", m.len()),
        Err(e) => println!("磁盘        : 缺失（{e}）"),
    }
    // 实际 zip 内容（条目不减的硬证据）
    let zs = zhiluo_lib::zipserve::ZipService::with_resolver(std::sync::Arc::new(
        match zhiluo_lib::library::LibraryResolver::new(lib.clone()) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("❌ 构建解析器失败: {e}");
                std::process::exit(1);
            }
        },
    ));
    let entries = zs.list_entries(&inner).unwrap_or_default();
    println!("zip 条目数  : {}", entries.len());
    if args.iter().any(|a| a == "--entries") {
        for e in &entries {
            println!("   · {e}");
        }
    }
    // 正文：**形态自适应**（M3/§20.3）—— md 包读 `note.md`（Markdown 原文），
    // 为知原生包读 `index.html`（再抽纯文本）。读不到就是真读不到，不做静默回退。
    match zs.read_note_body(&inner) {
        Ok((fmt, text)) => {
            let (entry, chars, bom) = match fmt {
                zhiluo_lib::zipserve::BodyFormat::Md => (
                    zhiluo_lib::md::NOTE_MD,
                    text.chars().count(),
                    zs.read_entry(&inner, zhiluo_lib::md::NOTE_MD)
                        .map(|b| b.starts_with(&[0xEF, 0xBB, 0xBF]))
                        .unwrap_or(false),
                ),
                zhiluo_lib::zipserve::BodyFormat::Html => (
                    "index.html",
                    zhiluo_lib::extract::extract_text(&text).chars().count(),
                    zs.read_entry(&inner, "index.html")
                        .map(|b| b.starts_with(&[0xEF, 0xBB, 0xBF]))
                        .unwrap_or(false),
                ),
            };
            println!(
                "正文形态    : {}（包内条目 {entry}）",
                match fmt {
                    zhiluo_lib::zipserve::BodyFormat::Md => "md 包（Markdown 源）",
                    zhiluo_lib::zipserve::BodyFormat::Html => "为知原生包（HTML 源）",
                }
            );
            println!(
                "正文        : {} 字符（源 {} 字节，BOM {}）",
                chars,
                text.len(),
                if bom { "有" } else { "无" }
            );
        }
        Err(e) => println!("正文        : 读取失败 {e:?}"),
    }
}

/// 库一致性自检。默认轻量档（只 stat 体积，秒级）；`--deep` 逐篇重算 MD5（慢，
/// 但这是唯一能发现「体积相符、内容已变」的手段 —— T9 验收口径）；
/// `--render` 逐篇走一遍**阅读渲染**（`read_note_document`，md 包要跑 pulldown-cmark），
/// 确认"库内每篇都读得出来"—— 这是 M2 遗留缺口（"可列可搜不可读"）的回归闸门。
fn cmd_verify_library(args: &[String]) {
    let lib = library_dir_arg(args);
    let deep = args.iter().any(|a| a == "--deep");
    let render = args.iter().any(|a| a == "--render");

    let status = zhiluo_lib::library::validate_library(&lib);
    if status.kind != "ready" {
        eprintln!("❌ 库不可用（{}）：{}", status.kind, status.reason);
        std::process::exit(2);
    }
    // 只读打开：自检是诊断动作，不得对库产生任何副作用（连 v2→v3 迁移也不做）
    let conn = match zhiluo_lib::manifest::open_readonly(&lib) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("❌ 打开库清单失败: {e}");
            std::process::exit(1);
        }
    };
    let schema = zhiluo_lib::manifest::get_meta(&conn, "schema_version")
        .ok()
        .flatten()
        .unwrap_or_else(|| "未知".into());
    println!(
        "🔍 库自检：{}（{} 篇，schema v{}，{} 档）",
        lib.display(),
        status.note_count,
        schema,
        if deep { "深度：逐篇比 MD5" } else { "轻量：只比体积" }
    );
    // 格式标识分布（1 次查询，免费）：md 包 / native 包各多少篇。
    // 注意这是**清单里的格式标识**，与包内实况的一致性由逐篇验收脚本核（§23）。
    // 注：`note` 表只存活跃行（墓碑在独立的 `deleted` 表里），故**没有** `deleted` 列可筛。
    let modes: Vec<(String, i64)> = conn
        .prepare("SELECT ifnull(export_mode,'(空)') m, count(*) FROM note GROUP BY m ORDER BY 2 DESC")
        .and_then(|mut st| {
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .map(|it| it.flatten().collect())
        })
        .unwrap_or_else(|e| {
            eprintln!("   清单格式标识：查询失败（{e}）");
            Vec::new()
        });
    if !modes.is_empty() {
        let desc = modes
            .iter()
            .map(|(m, n)| format!("{m} {n} 篇"))
            .collect::<Vec<_>>()
            .join(" / ");
        println!("   清单格式标识：{desc}");
    }
    let t0 = std::time::Instant::now();
    let warns = if deep {
        zhiluo_lib::manifest::check_invariants_deep(&conn, &lib)
    } else {
        zhiluo_lib::manifest::check_invariants(&conn, &lib)
    };
    let warns = match warns {
        Ok(w) => w,
        Err(e) => {
            eprintln!("❌ 自检失败: {e}");
            std::process::exit(1);
        }
    };
    let secs = t0.elapsed().as_secs_f64();
    // **按需下载**（`sync.download_policy = on_demand`）：本库的常态就是"清单有行、磁盘没有包"，
    // 把它当失败会让这个验收工具在合法状态下恒 rc=1（脚本与人都被带偏）。
    // 摘出来单独计数、照旧打印，但**不计入问题数**；全量模式下它是真问题，一字不改。
    let on_demand = zhiluo_lib::config::load_settings().sync.notes_on_demand();
    let (absent, warns): (Vec<String>, Vec<String>) = if on_demand {
        warns
            .into_iter()
            .partition(|w| zhiluo_lib::manifest::is_absent_warning(w))
    } else {
        (Vec::new(), warns)
    };
    if warns.is_empty() {
        println!("✅ 未发现问题（耗时 {secs:.2}s）");
        if let Some(w) = absent.first() {
            println!("   · 按需下载：{w} —— 已按设计跳过（打开即拉取，不参与检索）");
        }
    } else {
        println!("⚠ 发现 {} 条问题（耗时 {secs:.2}s）：", warns.len());
        for w in &warns {
            println!("   • {w}");
        }
        if let Some(w) = absent.first() {
            println!("   · 按需下载：{w} —— 已按设计跳过（打开即拉取，不参与检索）");
        }
        if !deep {
            println!("   提示：以上不含内容比对。查「体积相符但内容已变」请加 --deep。");
        }
        std::process::exit(1);
    }
    // 阅读渲染体检（M3）：逐篇走**读路径**（源文本 + 阅读文档），确认"库内每篇都读得出来"。
    // 两个口径分开测，因为它们的失败含义不同：
    //  ① `read_note_body` —— 源文本可读（形态判定 + 是否空正文）；
    //  ② `read_note_document` —— 阅读渲染可读（md 包跑 pulldown-cmark，原生包取 index.html）。
    // **空正文只计数不判失败**：真实库里有 36/37 字节的空页（源正文本身为空），
    // 它们渲染出空内容是**正确的**。判空必须看**源文本**而不是渲染结果 ——
    // md 渲染出的文档带内联 CSS，对"整份文档"抽文本的话 CSS 也算文本，会把空页漏报。
    if render {
        let resolver = match zhiluo_lib::library::LibraryResolver::new(lib.clone()) {
            Ok(r) => std::sync::Arc::new(r),
            Err(e) => {
                eprintln!("❌ 构建库解析器失败: {e}");
                std::process::exit(1);
            }
        };
        let zs = zhiluo_lib::zipserve::ZipService::with_resolver(resolver);
        // 空结果绝不能静默（踩过：列名写错 → 查询报错 → 0 篇"体检通过"，看着像好消息）
        // 带 `exported_path` 一起取：按需下载的库里有"清单有行、磁盘无包"的篇，
        // 它们没有正文可读 —— 必须**先判在不在**，否则体检会把 1780 篇全记成"读取失败"。
        let rows: Vec<(String, String)> = match conn
            .prepare("SELECT guid, exported_path FROM note ORDER BY guid")
            .and_then(|mut st| {
                st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                    .map(|it| it.flatten().collect())
            }) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("❌ 读取清单 guid 列表失败: {e}");
                std::process::exit(1);
            }
        };
        if rows.is_empty() {
            eprintln!("❌ 清单里没有任何活跃笔记（note 表为空），渲染体检无从谈起");
            std::process::exit(1);
        }
        let (mut not_local, mut checked) = (0usize, 0usize);
        let t0 = std::time::Instant::now();
        let (mut ok, mut empty, mut md, mut html) = (0usize, 0usize, 0usize, 0usize);
        let mut bad: Vec<String> = Vec::new();
        // 「保真溢出」计量（只对 md 包）：渲染出的代码块数 vs 源里的围栏数。
        // 两者本应相等 —— 渲染出的**多出来**的那些是 Markdown 把「以 Tab/4 空格开头的行」
        // 当成**缩进代码块**吃掉了，正文会被显示成代码（内容没丢，但呈现错了）。
        // 这是 M1 转换器与渲染器之间唯一能被自动化抓住的口径差，故常驻体检。
        let (mut fence_total, mut rendered_total) = (0usize, 0usize);
        let mut bleed: Vec<(usize, String)> = Vec::new();
        for (g, rel) in &rows {
            if !lib.join(rel).is_file() {
                not_local += 1; // 按需下载：包还在云端，没有正文可渲染（不是缺陷）
                continue;
            }
            checked += 1;
            let (fmt, src) = match zs.read_note_body(g) {
                Ok(v) => v,
                Err(e) => {
                    bad.push(format!("{g}: 正文源读取失败 {}", e.message()));
                    continue;
                }
            };
            match fmt {
                zhiluo_lib::zipserve::BodyFormat::Md => md += 1,
                zhiluo_lib::zipserve::BodyFormat::Html => html += 1,
            }
            if src.trim().is_empty() {
                empty += 1; // 空页是源数据事实，不算缺陷
            }
            match zs.read_note_document(g, g) {
                Ok(doc) => {
                    ok += 1;
                    if fmt == zhiluo_lib::zipserve::BodyFormat::Md {
                        let fences = src
                            .lines()
                            .filter(|l| l.trim_start().starts_with("```"))
                            .count()
                            / 2;
                        let rendered = doc.matches("<pre><code").count();
                        fence_total += fences;
                        rendered_total += rendered;
                        let extra = rendered.saturating_sub(fences);
                        if extra > 0 {
                            bleed.push((extra, g.clone()));
                        }
                    }
                }
                Err(e) => bad.push(format!("{g}: 阅读渲染失败 {}", e.message())),
            }
        }
        println!(
            "🔎 阅读链路体检：{}/{} 篇可渲染（md 包 {} / 原生包 {}；源正文为空 {} 篇{}），耗时 {:.2}s",
            ok,
            checked,
            md,
            html,
            empty,
            if not_local > 0 {
                format!("；{not_local} 篇尚未下载，未参与体检")
            } else {
                String::new()
            },
            t0.elapsed().as_secs_f64()
        );
        if md > 0 {
            bleed.sort_by(|a, b| b.0.cmp(&a.0));
            let notes_bleed = bleed.len();
            println!(
                "   代码块口径：源围栏 {} → 渲染 {}（多出 {}；涉及 {} 篇）",
                fence_total,
                rendered_total,
                rendered_total.saturating_sub(fence_total),
                notes_bleed
            );
            for (n, g) in bleed.iter().take(5) {
                println!("      • 多 {n} 块：{g}");
            }
        }
        if !bad.is_empty() {
            println!("⚠ 读取失败 {} 篇：", bad.len());
            for b in bad.iter().take(20) {
                println!("   • {b}");
            }
            std::process::exit(1);
        }
    }
}

fn cmd_save_note(args: &[String]) {
    let guid = match args.get(1) {
        Some(g) if !g.starts_with("--") => g.clone(),
        _ => {
            eprintln!("用法: wiz-cli save-note <guid> --file <new.md|new.html> [--md|--html] [--library-dir <dir>]");
            std::process::exit(1);
        }
    };
    let file = match flag_value(args, "--file").or_else(|| flag_value(args, "--html")) {
        Some(f) => f,
        None => {
            eprintln!("缺少 --file <new.md|new.html>（新正文文件；UTF-8）");
            std::process::exit(1);
        }
    };
    let text = match std::fs::read_to_string(&file) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("❌ 读取 {file} 失败: {e}");
            std::process::exit(1);
        }
    };
    // 形态：默认**按包内实况自动分派**（M3/§20.8，与 UI 同一条路径）；
    // `--md` / `--html` 强制指定，用于验收时明确打某一支（形态不符会明确报错，不静默改造）。
    let forced = if args.iter().any(|a| a == "--md") {
        Some(zhiluo_lib::zipserve::BodyFormat::Md)
    } else if args.iter().any(|a| a == "--html") {
        Some(zhiluo_lib::zipserve::BodyFormat::Html)
    } else {
        None
    };
    let lib = library_dir_arg(args);
    let index_db = library_index_db_arg(args, &lib);
    run_write(&lib, "save-note", || match forced {
        Some(zhiluo_lib::zipserve::BodyFormat::Md) => {
            zhiluo_lib::library::save_note_md(&lib, &index_db, &guid, &text)
        }
        Some(zhiluo_lib::zipserve::BodyFormat::Html) => {
            zhiluo_lib::library::save_note_html(&lib, &index_db, &guid, &text)
        }
        None => zhiluo_lib::library::save_note_body(&lib, &index_db, &guid, &text),
    });
}

/// 取位置参数；形如 `--xxx` 的值一律拒绝。
///
/// 用途：`rename-note <guid> <new-title>` 这类命令里标题/目录是**位置参数**。若按
/// `--title "x"` 的习惯传参，旧写法会把字面量 `--title` 当标题**静默写进库**
/// （真机验收踩到过：库内文件名变成 `--title.zip`）。宁可直接报错，也不静默毁数据。
fn positional_arg(args: &[String], idx: usize, field: &str, usage: &str) -> String {
    match args.get(idx) {
        Some(v) if !v.starts_with("--") => v.clone(),
        Some(v) => {
            eprintln!("❌ {field} 收到 `{v}`：这看起来是选项名而非值（位置参数不能以 `--` 开头）");
            eprintln!("用法: {usage}");
            std::process::exit(2);
        }
        None => {
            eprintln!("用法: {usage}");
            std::process::exit(1);
        }
    }
}

fn cmd_rename_note(args: &[String]) {
    const USAGE: &str = "wiz-cli rename-note <guid> <new-title> [--library-dir <dir>]";
    let guid = positional_arg(args, 1, "guid", USAGE);
    let title = positional_arg(args, 2, "新标题", USAGE);
    let lib = library_dir_arg(args);
    let index_db = library_index_db_arg(args, &lib);
    run_write(&lib, "rename-note", || {
        zhiluo_lib::library::rename_note(&lib, &index_db, &guid, &title)
    });
}

/// 设置标签：`set-tags <guid> "标签1,标签2"`（整组替换；空串 = 清空）。
///
/// 为什么用「一个位置参数 + 逗号分隔」而不是可重复的 `--tag`：CLI 是验收床，
/// 一条命令要能在脚本里一眼看出"这次到底设成了什么"；逗号串的最终值由库层
/// `normalize_tags` 规范化（trim / 去空 / 去重），命令与 GUI 共用同一口径。
fn cmd_set_tags(args: &[String]) {
    const USAGE: &str = "wiz-cli set-tags <guid> \"标签1,标签2\" [--library-dir <dir>]（空串 = 清空）";
    let guid = positional_arg(args, 1, "guid", USAGE);
    let raw = match args.get(2) {
        Some(v) if !v.starts_with("--") => v.clone(),
        Some(v) => {
            eprintln!("❌ 标签收到 `{v}`：这看起来是选项名而非值");
            eprintln!("用法: {USAGE}");
            std::process::exit(2);
        }
        None => {
            eprintln!("用法: {USAGE}");
            std::process::exit(1);
        }
    };
    let tags: Vec<String> = raw
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let lib = library_dir_arg(args);
    let index_db = library_index_db_arg(args, &lib);
    run_write(&lib, "set-tags", || {
        zhiluo_lib::library::set_note_tags(&lib, &index_db, &guid, &tags)
    });
    // 回读清单，打印**库内实际值**（而不是命令行输入）—— 规范性由库层决定
    match zhiluo_lib::library::note_tags(&lib, &guid) {
        Ok(t) if t.is_empty() => println!("   标签: （无）"),
        Ok(t) => println!("   标签: {}", t.join(", ")),
        Err(e) => eprintln!("  ⚠ 回读标签失败: {e}"),
    }
}

fn cmd_move_note(args: &[String]) {
    const USAGE: &str = "wiz-cli move-note <guid> \"/目标/目录/\" [--library-dir <dir>]";
    let guid = positional_arg(args, 1, "guid", USAGE);
    let loc = positional_arg(args, 2, "目标目录", USAGE);
    let lib = library_dir_arg(args);
    let index_db = library_index_db_arg(args, &lib);
    run_write(&lib, "move-note", || {
        zhiluo_lib::library::move_note(&lib, &index_db, &guid, &loc)
    });
}

fn cmd_delete_note(args: &[String]) {
    const USAGE: &str = "wiz-cli delete-note <guid> [--library-dir <dir>]";
    let guid = positional_arg(args, 1, "guid", USAGE);
    let lib = library_dir_arg(args);
    let index_db = library_index_db_arg(args, &lib);
    run_write(&lib, "delete-note", || {
        zhiluo_lib::library::delete_note(&lib, &index_db, &guid)
    });
    println!("   → 回收站: {}", lib.join("_trash").display());
}

/// 从回收站恢复（T7）：文件回原路径 + 按墓碑快照逐字段还原清单行
fn cmd_restore_note(args: &[String]) {
    let guid = match args.get(1) {
        Some(g) if !g.starts_with("--") => g.clone(),
        _ => {
            eprintln!("用法: wiz-cli restore-note <guid> [--library-dir <dir>]");
            std::process::exit(1);
        }
    };
    let lib = library_dir_arg(args);
    let index_db = library_index_db_arg(args, &lib);
    run_write(&lib, "restore-note", || {
        zhiluo_lib::library::restore_note(&lib, &index_db, &guid)
    });
}

/// 列出库回收站（只读打开清单；不触发迁移 —— v3 库按列存在性降级为"无恢复载荷"）
fn cmd_list_trash(args: &[String]) {
    let lib = library_dir_arg(args);
    let items = match zhiluo_lib::library::list_trash(&lib) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("❌ 读取回收站失败: {e}");
            std::process::exit(1);
        }
    };
    println!("🗑  回收站：{}（{} 项）", lib.join("_trash").display(), items.len());
    for it in &items {
        println!(
            "  [{}] {}  ← {}（{} B，移除于 {}，剩 {} 天）",
            it.guid, it.title, it.last_path, it.size, it.removed_at, it.days_left
        );
        if !it.restorable {
            println!("      ⚠️ 不可恢复：{}", it.reason);
        } else if !it.has_snapshot {
            println!("      ⚠️ 无恢复载荷（v3 及更早墓碑）：只能恢复文件，不能还原清单行");
        }
        if let Some(t) = &it.trash_rel {
            println!("      文件：{t}");
        }
    }
}

/// 在独立 tokio 运行时里跑 async 任务（CLI 单命令进程，直接 block_on）
fn run_in_blocking<F: std::future::Future>(fut: F) -> F::Output {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("构建 tokio 运行时失败")
        .block_on(fut)
}

// ---------- 对象存储同步（新引擎；docs/对象存储开发定稿V2.md） ----------
//
// 与旧引擎的 `cloud-*` 命令**完全独立**：独立配置段（settings.json 的 `obj`）、
// 独立状态文件（objstate.json）、独立告警码。两代命令不共用入口。
//
// ⚠️ 这些命令读的配置来自 `settings.json`，而 `settings.json` 的位置由
// `wiz_home()` 决定（`ZHILUO_HOME` 可覆盖）⇒ 验收测试用隔离 HOME 跑。

use zhiluo_lib::objstore::service as objsvc;

/// `obj-config`：不带参数 ⇒ 打印当前配置（secret 掩码）；
/// 带参数 ⇒ 写入配置（并把 secret 存进钥匙串）。
fn cmd_obj_config(args: &[String]) {
    let mut s = zhiluo_lib::config::load_settings();
    let mut touched = false;

    if let Some(v) = flag_value(args, "--endpoint") {
        s.obj.endpoint = v;
        touched = true;
    }
    if let Some(v) = flag_value(args, "--bucket") {
        s.obj.bucket = v;
        touched = true;
    }
    if let Some(v) = flag_value(args, "--region") {
        s.obj.region = v;
        touched = true;
    }
    if let Some(v) = flag_value(args, "--user") {
        s.obj.user = v;
        touched = true;
    }
    if let Some(v) = flag_value(args, "--lib") {
        s.obj.lib = v;
        touched = true;
    }
    if let Some(v) = flag_value(args, "--device") {
        s.obj.device = v;
        touched = true;
    }
    if let Some(v) = flag_value(args, "--device-name") {
        s.obj.device_name = v;
        touched = true;
    }
    if let Some(v) = flag_value(args, "--library-dir") {
        s.library_dir = Some(v);
        touched = true;
    }
    if args.iter().any(|a| a == "--enabled") {
        s.obj.enabled = true;
        touched = true;
    }
    if args.iter().any(|a| a == "--disabled") {
        s.obj.enabled = false;
        touched = true;
    }
    if args.iter().any(|a| a == "--path-style") {
        s.obj.path_style = true;
        touched = true;
    }
    if args.iter().any(|a| a == "--virtual-host") {
        s.obj.path_style = false;
        touched = true;
    }

    let secret = flag_value(args, "--secret");
    if let Some(sk) = &secret {
        if !sk.is_empty() {
            s.obj.access_key_id = flag_value(args, "--access-key-id")
                .unwrap_or_else(|| s.obj.access_key_id.clone());
        }
    }

    if !touched && secret.as_deref().unwrap_or("").is_empty() {
        // 只打印
        println!("对象存储同步配置（新引擎）：");
        println!("  enabled        = {}", s.obj.enabled);
        println!("  endpoint       = {}", s.obj.endpoint);
        println!("  bucket         = {}", s.obj.bucket);
        println!("  region         = {}", s.obj.region);
        println!("  path_style     = {}", s.obj.path_style);
        println!(
            "  access_key_id  = {}",
            zhiluo_lib::credential::redact_ak(&s.obj.access_key_id)
        );
        println!("  user           = {}", s.obj.user);
        println!("  lib            = {}", s.obj.lib);
        println!("  device         = {}", s.obj.device);
        println!("  device_name    = {}", s.obj.device_name);
        println!(
            "  credential_set = {}",
            !s.obj.credential_user.is_empty()
                && zhiluo_lib::credential::read_secret(&s.obj.credential_user).is_ok()
        );
        println!(
            "  library_dir    = {}",
            s.library_dir.as_deref().unwrap_or("（未设置）")
        );
        return;
    }

    // 校验（H1 / uuid / endpoint 口径）—— 先校验再落盘，别把非法配置写进去
    let cfg = match objsvc::obj_config(&s) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("❌ 配置非法: {e}");
            std::process::exit(1);
        }
    };
    s.obj.credential_user = objsvc::obj_credential_user(&cfg);

    if let Some(sk) = secret {
        if !sk.is_empty() {
            // 逃生通道生效时（`ZHILUO_SYNC_SECRET` / 旧名回退已设）不必写钥匙串 ——
            // CI / 沙箱里钥匙串可能不可用（`UNIX[Operation not permitted]`）。
            let escape = zhiluo_lib::config::pick_env(
                std::env::var("ZHILUO_SYNC_SECRET").ok().as_deref(),
                std::env::var("WIZREADER_SYNC_SECRET").ok().as_deref(),
            ).is_some();
            if escape {
                println!("ℹ️  检测到 ZHILUO_SYNC_SECRET，跳过钥匙串写入（逃生通道）");
            } else {
                if let Err(e) = zhiluo_lib::credential::store_secret(&s.obj.credential_user, &sk) {
                    eprintln!("❌ 写钥匙串失败: {e}");
                    std::process::exit(1);
                }
                println!("✅ 凭据已写入钥匙串（条目 {}）", s.obj.credential_user);
            }
        }
    }

    if let Err(e) = zhiluo_lib::config::save_settings(&s) {
        eprintln!("❌ 落盘失败: {e}");
        std::process::exit(1);
    }
    println!("✅ 配置已保存");
    println!("   账号 user  = {}", s.obj.user);
    println!("   库   lib   = {}", s.obj.lib);
    println!("   设备 device= {}", s.obj.device);
}

/// `obj-probe`：I6 前置检查 + 首配对判断
fn cmd_obj_probe(_args: &[String]) {
    let run = async move {
        let s = zhiluo_lib::config::load_settings();
        let cfg = objsvc::obj_config(&s)?;
        let secret = objsvc::secret_for(&cfg)?;
        let store = objsvc::build_store(&cfg, &secret)?;
        let prefix = cfg.prefix()?;
        let p = objsvc::probe_target(
            &store,
            &prefix,
            &zhiluo_lib::config::wiz_home(),
            &cfg,
        )
        .await?;
        Ok::<_, String>(p)
    };
    match run_in_blocking(run) {
        Ok(p) => {
            println!("动作   = {}", p.action);
            println!("云端维度 = {} / 本地维度 = {}", p.cloud, p.local);
            println!("兼容场景 = {}", p.kind);
            println!("说明   = {}", p.message);
            println!("目标前缀对象 = {}", p.cloud_objects);
            println!("桶内对象     = {}", p.bucket_objects);
            println!("云端设备     = {}", p.cloud_devices.join(", "));
            println!("云端快照     = {}", p.has_snapshot);
            println!("本地状态存在 = {}", p.local_state_exists);
            println!("身份一致     = {}", p.same_identity);
            println!("需清本地     = {}", p.need_reset_local);
            println!("状态陈旧     = {}", p.state_stale);
        }
        Err(e) => {
            eprintln!("❌ {e}");
            std::process::exit(1);
        }
    }
}

/// `obj-sync`：跑一次同步（相位 A → B → C）
///
/// `--reset-local` = **丢弃本地同步状态、本地笔记不动**（云端被清空后重新发布用），
/// 不是「清本地笔记」；配对（清笔记）请走 GUI 的原子配对流程。
fn cmd_obj_sync(args: &[String]) {
    let reset = args.iter().any(|a| a == "--reset-local");
    let run = async move {
        let s = zhiluo_lib::config::load_settings();
        let ctx = objsvc::build_context_from_settings(&s)?;
        objsvc::run_sync(&ctx, reset).await
    };
    match run_in_blocking(run) {
        Ok(rep) => {
            println!("结果   = {}", rep.outcome.label());
            println!(
                "相位A  请求 {} / 段 {} / 记录 {}",
                rep.phase_a.requests, rep.phase_a.segments, rep.phase_a.records
            );
            println!(
                "相位B  请求 {} / 字节 {} / 落盘 {} 篇",
                rep.phase_b.requests, rep.phase_b.bytes, rep.phase_b.notes
            );
            println!(
                "相位C  请求 {} / 字节 {} / 提交 {} 篇",
                rep.phase_c.requests, rep.phase_c.bytes, rep.phase_c.notes
            );
            if !rep.committed.is_empty() {
                println!("提交清单：");
                for (g, rev) in &rep.committed {
                    println!("  {g}  rev={rev}");
                }
            }
            if !rep.alarms.is_empty() {
                println!("告警：");
                for a in &rep.alarms {
                    println!("  [{}] {:?} {}", a.code, a.severity, a.message);
                }
            }
        }
        Err(e) => {
            eprintln!("❌ {e}");
            std::process::exit(1);
        }
    }
}

/// `obj-compact`：压缩（折叠老段 → 写快照）
fn cmd_obj_compact(_args: &[String]) {
    let run = async move {
        let s = zhiluo_lib::config::load_settings();
        let ctx = objsvc::build_context_from_settings(&s)?;
        objsvc::run_compact(&ctx).await
    };
    match run_in_blocking(run) {
        Ok(r) => {
            println!("跳过   = {}", r.skipped);
            println!("原因   = {}", r.reason);
            println!("快照   = {}", r.snapshot_hash.as_deref().unwrap_or("（无）"));
            println!("折叠段 = {}", r.segments);
            println!("折叠记录 = {}", r.records);
        }
        Err(e) => {
            eprintln!("❌ {e}");
            std::process::exit(1);
        }
    }
}

/// `obj-gc`：云端 GC
fn cmd_obj_gc(_args: &[String]) {
    let run = async move {
        let s = zhiluo_lib::config::load_settings();
        let ctx = objsvc::build_context_from_settings(&s)?;
        let mut cursor = zhiluo_lib::objstore::maintain::GcCursor::default();
        objsvc::run_gc(&ctx, &mut cursor).await
    };
    match run_in_blocking(run) {
        Ok(r) => {
            println!("跳过   = {}", r.skipped);
            println!("原因   = {}", r.reason);
            println!("扫描   = {}", r.scanned);
            println!("可达集 = {}", r.reachable);
            println!("删除   = {}", r.deleted.len());
            for k in &r.deleted {
                println!("  - {k}");
            }
        }
        Err(e) => {
            eprintln!("❌ {e}");
            std::process::exit(1);
        }
    }
}

/// `obj-rebuild`：重建云端（§3.7：清 `{user}/{lib}/` + 本机全量重上行）
fn cmd_obj_rebuild(_args: &[String]) {
    let run = async move {
        let s = zhiluo_lib::config::load_settings();
        let ctx = objsvc::build_context_from_settings(&s)?;
        objsvc::rebuild_cloud(&ctx).await
    };
    match run_in_blocking(run) {
        Ok(r) => {
            println!("删除对象 = {}", r.deleted);
            println!("状态重置 = {}", r.state_reset);
            println!("重传篇数 = {}", r.published);
            println!("说明     = {}", r.message);
        }
        Err(e) => {
            eprintln!("❌ {e}");
            std::process::exit(1);
        }
    }
}

/// `obj-purge`：删除云端 `{user}/{lib}/` 下的全部对象（**破坏性**；验收清理用）
fn cmd_obj_purge(_args: &[String]) {
    let run = async move {
        let s = zhiluo_lib::config::load_settings();
        let cfg = objsvc::obj_config(&s)?;
        let secret = objsvc::secret_for(&cfg)?;
        let store = objsvc::build_store(&cfg, &secret)?;
        let prefix = cfg.prefix()?;
        objsvc::purge_cloud(&store, &prefix).await
    };
    match run_in_blocking(run) {
        Ok(n) => println!("已删除 {n} 个云端对象"),
        Err(e) => {
            eprintln!("❌ {e}");
            std::process::exit(1);
        }
    }
}

/// `create-note <title> --location <loc> --file <md>`：库内新建一篇
fn cmd_create_note(args: &[String]) {
    let title = match args.get(1).filter(|s| !s.starts_with("--")) {
        Some(t) => t.clone(),
        None => {
            eprintln!("用法: wiz-cli create-note <title> --location <loc> --file <body.md> [--library-dir <dir>]");
            std::process::exit(1);
        }
    };
    let file = match flag_value(args, "--file") {
        Some(f) => f,
        None => {
            eprintln!("缺少 --file <body.md>（初始正文，Markdown）");
            std::process::exit(1);
        }
    };
    let md = match std::fs::read_to_string(&file) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("❌ 读取 {file} 失败: {e}");
            std::process::exit(1);
        }
    };
    let location = flag_value(args, "--location").unwrap_or_else(|| "未分类".into());
    let lib = library_dir_arg(args);
    let index_db = library_index_db_arg(args, &lib);
    run_write(&lib, "create-note", || {
        zhiluo_lib::library::create_note(&lib, &index_db, &title, &location, &md)
    });
}

/// `init-library [--library-dir <dir>]`：**建一个空库**（清单 + 派生索引）。
///
/// 这是「空库 ⇒ 待导入」到「空库但可读」的入口：`create-note` 等写操作要求
/// 清单已存在（`validate_library` 判 `empty` 时直接拒）。
fn cmd_init_library(args: &[String]) {
    let lib = library_dir_arg(args);
    let index_db = library_index_db_arg(args, &lib);
    match zhiluo_lib::library::init_empty_library_manifest(&lib, &index_db) {
        Ok(()) => {
            println!("✅ 空库已就绪: {}", lib.display());
            println!("   清单 = {}", lib.join("export.db").display());
            println!("   索引 = {}", index_db.display());
        }
        Err(e) => {
            eprintln!("❌ 初始化失败: {e}");
            std::process::exit(1);
        }
    }
}

fn flag_value(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn default_data_dir() -> Option<PathBuf> {
    // 从应用配置 ~/.zhiluo/settings.json 读取（若已设置）
    zhiluo_lib::config::load_settings().source_dir.map(PathBuf::from)
}

// ---------------- Markdown（§20：库内格式改 md 包） ----------------

/// 直接读某个 zip 文件里的 `index.html`（BOM 已剥离）。
/// 给 `md-export` 用（它的输入恒为**为知原生 zip**：整目录扫 `notes/` 下的原始包），
/// 不依赖库清单或源索引。
fn read_zip_index_html(path: &std::path::Path) -> Result<String, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut z = zip::ZipArchive::new(f).map_err(|e| format!("{}: {e}", path.display()))?;
    // 为知 zip 的正文条目名固定为 index.html；个别缺损篇按失败计
    let mut entry = z
        .by_name("index.html")
        .map_err(|_| format!("{}: 无 index.html 条目", path.display()))?;
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut entry, &mut buf).map_err(|e| e.to_string())?;
    Ok(zhiluo_lib::zipserve::decode_utf8_sig(&buf))
}

/// 从**裸 zip 文件**读正文源文本，形态自适应（M3/§20.3）：有 `note.md` 取它，否则取
/// `index.html`。给 `md-preview --zip` 用 —— 这样"库内 md 包"与"源原生 zip"都能喂。
fn read_zip_note_source(
    path: &std::path::Path,
) -> Result<(zhiluo_lib::zipserve::BodyFormat, String), String> {
    use zhiluo_lib::zipserve::BodyFormat;
    let f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut z = zip::ZipArchive::new(f).map_err(|e| format!("{}: {e}", path.display()))?;
    let names: Vec<String> = z.file_names().map(|s| s.to_string()).collect();
    let is_md = names.iter().any(|n| n == zhiluo_lib::md::NOTE_MD);
    let entry = if is_md { zhiluo_lib::md::NOTE_MD } else { "index.html" };
    let mut e = z
        .by_name(entry)
        .map_err(|_| format!("{}: 包内既无 note.md 也无 index.html", path.display()))?;
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut e, &mut buf).map_err(|e| e.to_string())?;
    let fmt = if is_md { BodyFormat::Md } else { BodyFormat::Html };
    Ok((fmt, zhiluo_lib::zipserve::decode_utf8_sig(&buf)))
}

/// 按 `--zip` > 库 > 源 的优先级取某篇的正文**源文本**（形态自适应），
/// 返回 `(形态, 源文本, 来源描述)`。
///
/// 形态一并回传是 M3 的关键：md 包里的正文**已经**是 Markdown，再跑一遍
/// HTML→MD 转换只会把 Markdown 当 HTML 洗一遍（表格/围栏全毁）。
fn load_note_source(
    args: &[String],
    guid: &str,
) -> Result<(zhiluo_lib::zipserve::BodyFormat, String, String), String> {
    use zhiluo_lib::zipserve::BodyFormat;
    if let Some(z) = flag_value(args, "--zip") {
        let p = PathBuf::from(&z);
        let (fmt, text) = read_zip_note_source(&p)?;
        return Ok((fmt, text, format!("zip:{}", p.display())));
    }
    let lib = library_dir_arg(args);
    if lib.join("export.db").is_file() {
        if let Ok(r) = zhiluo_lib::library::LibraryResolver::new(lib.clone()) {
            let zs = zhiluo_lib::zipserve::ZipService::with_resolver(std::sync::Arc::new(r));
            if let Ok((fmt, text)) = zs.read_note_body(guid) {
                return Ok((fmt, text, format!("library:{}", lib.display())));
            }
        }
    }
    let data_dir = flag_value(args, "--data-dir")
        .map(PathBuf::from)
        .or_else(default_data_dir)
        .ok_or_else(|| "库不可读且未配置数据源目录（--library-dir / --data-dir）".to_string())?;
    let zs = zhiluo_lib::zipserve::ZipService::new(data_dir.join("notes"));
    let html = zs
        .read_index_html(guid)
        .map_err(|e| format!("读源笔记失败: {e:?}"))?;
    Ok((BodyFormat::Html, html, format!("source:{}", data_dir.display())))
}

fn cmd_md_preview(args: &[String]) {
    let guid = match args.get(1).filter(|s| !s.starts_with("--")) {
        Some(g) => g.clone(),
        None => {
            eprintln!(
                "用法: wiz-cli md-preview <guid> [--zip <path>] [--library-dir <dir>] [--data-dir <dir>] [--html|--doc] [--out <file>] [--stats]"
            );
            std::process::exit(1);
        }
    };
    let (fmt, src, origin) = match load_note_source(args, &guid) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("❌ {e}");
            std::process::exit(1);
        }
    };
    // md 包：正文**已是** Markdown，直接采用（不转换、不计统计）；
    // 原生包：跑一遍 HTML→MD。两者的产物形态相同，故下游（--html/--doc/--out）共用一条路。
    let already_md = fmt == zhiluo_lib::zipserve::BodyFormat::Md;
    let (md, stats) = if already_md {
        (src.clone(), zhiluo_lib::md::MdStats::default())
    } else {
        zhiluo_lib::md::html_to_md_with_stats(&src)
    };
    let text = if args.iter().any(|a| a == "--doc") {
        zhiluo_lib::md::md_to_html_document(&md, &guid)
    } else if args.iter().any(|a| a == "--html") {
        zhiluo_lib::md::md_to_html(&md)
    } else {
        md.clone()
    };
    match flag_value(args, "--out") {
        Some(p) => match std::fs::write(&p, text.as_bytes()) {
            Ok(_) => eprintln!("✅ 已写入 {}（{} 字节）", p, text.len()),
            Err(e) => {
                eprintln!("❌ 写入失败: {e}");
                std::process::exit(1);
            }
        },
        None => println!("{text}"),
    }
    if already_md {
        eprintln!(
            "来源 {}   形态 md 包（包内 note.md 即 Markdown，未做转换）   正文 {} 字节   md {} 字节",
            origin,
            src.len(),
            md.len()
        );
    } else {
        eprintln!(
            "来源 {}   形态 为知原生包   原文 {} 字节 / md {} 字节   代码块 {}（含代码排版表 {}）/ 吞镜像 {} / 表格 {} / 摊平布局表 {} / 丢弃内联图 {}",
            origin,
            src.len(),
            md.len(),
            stats.code_blocks,
            stats.code_tables,
            stats.mirrors,
            stats.tables,
            stats.layout_tables,
            stats.dropped_data_imgs
        );
    }
}

fn collect_zips(root: &std::path::Path, out: &mut Vec<PathBuf>) {
    let rd = match std::fs::read_dir(root) {
        Ok(r) => r,
        Err(_) => return,
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect_zips(&p, out);
            continue;
        }
        let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
        // 两种形态都要收：库内是 `{标题}.zip`；为知源笔记是**无扩展名的 `{GUID}`**
        // （内容同样是 zip），M2 导入改 md 时要直接吃源目录。
        let is_zip = p.extension().map(|x| x == "zip").unwrap_or(false);
        let is_src_note =
            !name.contains('.') && zhiluo_lib::zipserve::normalize_guid(name).is_some();
        if is_zip || is_src_note {
            out.push(p);
        }
    }
}

fn cmd_md_export(args: &[String]) {
    let positional =
        |i: usize| -> Option<PathBuf> { args.get(i).filter(|s| !s.starts_with("--")).map(PathBuf::from) };
    let (src, dest) = match (positional(1), positional(2)) {
        (Some(a), Some(b)) => (a, b),
        _ => {
            eprintln!("用法: wiz-cli md-export <src_dir> <dest_dir> [--limit N]");
            std::process::exit(1);
        }
    };
    let limit: usize = flag_value(args, "--limit")
        .and_then(|v| v.parse().ok())
        .unwrap_or(usize::MAX);

    let mut zips = Vec::new();
    collect_zips(&src, &mut zips);
    zips.sort();
    if zips.len() > limit {
        zips.truncate(limit);
    }
    if zips.is_empty() {
        eprintln!("❌ {} 下没有 .zip", src.display());
        std::process::exit(1);
    }

    let t0 = std::time::Instant::now();
    let (mut ok, mut failed, mut code, mut code_tbl, mut tables, mut layout, mut mirrors) =
        (0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    let mut failures: Vec<String> = Vec::new();
    for z in &zips {
        let html = match read_zip_index_html(z) {
            Ok(h) => h,
            Err(e) => {
                failed += 1;
                if failures.len() < 5 {
                    failures.push(e);
                }
                continue;
            }
        };
        let (md, st) = zhiluo_lib::md::html_to_md_with_stats(&html);
        code += st.code_blocks;
        code_tbl += st.code_tables;
        tables += st.tables;
        layout += st.layout_tables;
        mirrors += st.mirrors;
        let rel = z.strip_prefix(&src).unwrap_or(z);
        let mut target = dest.join(rel);
        target.set_extension("md");
        if let Some(parent) = target.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match std::fs::write(&target, md.as_bytes()) {
            Ok(_) => ok += 1,
            Err(e) => {
                failed += 1;
                if failures.len() < 5 {
                    failures.push(format!("{}: {e}", target.display()));
                }
            }
        }
    }
    println!(
        "✅ 转换 {} 篇（失败 {}）→ {}\n   代码块 {}（其中代码排版表 {}）/ 表格 {} / 摊平布局表 {} / 吞镜像 {}   耗时 {} ms",
        ok,
        failed,
        dest.display(),
        code,
        code_tbl,
        tables,
        layout,
        mirrors,
        t0.elapsed().as_millis()
    );
    for f in &failures {
        eprintln!("   ⚠️ {f}");
    }
}
