//! 记录级核对：查一个值，把它所在的每一条记录原样打出来。
//!
//! 用途是回答"为什么我查自己的身份证，出来的姓名/电话/地址全是别人的"：
//! 如果一条记录里出现两个姓名、两个身份证，说明问题在解析（列错位、身份证被
//! 四舍五入）；如果每条记录都只有一个人、但那些记录确实属于别人，说明问题在
//! 源数据本身（同一个号在多个库里被写成了不同的人）。

use std::path::PathBuf;

use anyhow::Result;

use crate::graph;
use crate::model::Kind;
use crate::normalize::id_checksum_ok;
use crate::seg::{self, SegDb};

pub struct AuditOpts {
    pub db: PathBuf,
    pub q: String,
    /// 每个实体最多展开多少条记录
    pub records: usize,
    /// 每条记录打出多少个实体
    pub ents: usize,
}

pub fn run(o: AuditOpts) -> Result<()> {
    let db = SegDb::open(&o.db)?;
    let hits = graph::search(&db, &o.q, None, 10)?;
    if hits.is_empty() {
        println!("没有命中：{}", o.q);
        return Ok(());
    }

    for h in &hits {
        let Some(id) = graph::unhex(&h.id) else { continue };
        let recs = db.postings_of(id)?;
        println!(
            "\n[{}] {}   出现记录数={}  邻居={:?}",
            h.kind, h.label, recs.len(), h.deg_by_kind
        );

        let mut dup_name = 0usize;
        let mut dup_id = 0usize;
        let mut shown = 0usize;
        for rec in recs.iter() {
            if shown >= o.records {
                println!("  … 还有 {} 条记录未显示（--records 调大）", recs.len() - shown);
                break;
            }
            shown += 1;
            let ents = db.record(*rec)?;
            let mut names = 0usize;
            let mut ids = 0usize;
            let mut line: Vec<String> = Vec::new();
            for (k, idx) in ents.iter().take(o.ents) {
                let kind = Kind::from_u8(*k);
                let eid = seg::pack_id(*k, *idx as u64);
                let node = db.get_node(eid)?;
                let val = match node {
                    Some(n) => n.value,
                    None => format!("<idx {idx}>"),
                };
                let bad = kind == Kind::IdCard && val.len() == 18 && !id_checksum_ok(&val);
                if kind == Kind::Name {
                    names += 1;
                }
                if kind == Kind::IdCard {
                    ids += 1;
                }
                let mark = if bad { " ⚠校验位" } else { "" };
                let v: String = val.chars().take(40).collect();
                line.push(format!("{}={}{}", kind.as_str(), v, mark));
            }
            if names > 1 {
                dup_name += 1;
            }
            if ids > 1 {
                dup_id += 1;
            }
            let flag = if names > 1 || ids > 1 {
                "  ← 一条记录里有多人，解析有问题"
            } else {
                ""
            };
            let src = match db.origin(*rec) {
                Some((path, ln)) => {
                    let low = path.to_ascii_lowercase();
                    let is_sheet = low.ends_with(".xls")
                        || low.ends_with(".xlsx")
                        || low.ends_with(".xlsm")
                        || low.ends_with(".xlsb")
                        || low.ends_with(".ods");
                    if is_sheet {
                        format!(" ← {path} sheet #{} 行 {}", ln >> 24, ln & 0xff_ffff)
                    } else if low.ends_with(".sql") {
                        format!(" ← {path} 第 {ln} 条语句")
                    } else {
                        format!(" ← {path}:{ln}")
                    }
                }
                None => String::new(),
            };
            println!("  R{rec}{src}");
            println!("       {}{}", line.join(" | "), flag);
        }

        if dup_name > 0 || dup_id > 0 {
            println!(
                "  结论：{dup_name} 条记录有多个姓名，{dup_id} 条记录有多个身份证 —— 这是解析/列错位问题，应重跑 build 并检查该文件的表头"
            );
        } else if recs.len() > 1 {
            println!(
                "  结论：每条记录都只有一个人，但它们确实是 {} 条独立来源的记录；若姓名/电话互相不一致，说明源数据里这个号被写给了不同的人（去重规则无法替你判断谁是真的）",
                recs.len()
            );
        }
    }
    Ok(())
}
