//! 造一批「像真实脏数据」的样本：全角、缺字段、脏电话、15 位老身份证、
//! 同名不同人、同址多人、家庭成员、经办人、CSV 无表头、SQL dump。

use std::io::Write;
use std::path::Path;

use anyhow::Result;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[(self.next() as usize) % v.len()]
    }
    fn n(&mut self, max: u64) -> u64 {
        self.next() % max
    }
}

const SURNAME: &[&str] = &["李", "王", "张", "刘", "陈", "杨", "赵", "黄", "周", "吴", "徐", "孙", "马", "朱", "胡", "郭", "何", "高", "林", "罗"];
const GIVEN: &[&str] = &["刚", "伟", "芳", "娜", "秀英", "敏", "静", "丽", "强", "磊", "军", "洋", "勇", "艳", "杰", "娟", "涛", "明", "超", "秀兰", "霞", "平", "刚", "建国", "桂英"];
const DISTRICTS: &[&str] = &["青羊区", "锦江区", "武侯区", "成华区", "金牛区", "高新区", "天府新区", "龙泉驿区"];
const ROADS: &[&str] = &["光华大道一段", "人民中路二段", "蜀都大道", "二环路西二段", "科华北路", "天府大道北段", "清江东路", "玉沙路"];
const COMM: &[&str] = &["示例花园", "模板雅苑", "演示新村", "样例嘉园", "模拟公馆", "虚构华庭", "样板里", "虚拟广场"];
const AGENTS: &[&str] = &["张伟", "王五", "刘敏", "陈军", "李静"];

fn chengdu_addr(r: &mut Rng) -> String {
    format!(
        "四川省成都市{}{}{}号{}{}栋{}单元{}室",
        r.pick(DISTRICTS),
        r.pick(ROADS),
        r.n(500) + 1,
        r.pick(COMM),
        r.n(20) + 1,
        r.n(6) + 1,
        r.n(30) + 101
    )
}

fn phone(r: &mut Rng) -> String {
    format!("1{}{}", 3 + r.n(6), format!("{:09}", r.n(1_000_000_000)))
}

fn landline(r: &mut Rng) -> String {
    format!("028-8{:07}", r.n(10_000_000))
}

fn idcard(r: &mut Rng, seq: u64) -> String {
    let area = ["510105", "510107", "510106", "510108", "510122"][(r.next() % 5) as usize];
    let year = 1960 + r.n(45);
    let month = 1 + r.n(12);
    let day = 1 + r.n(28);
    let body = format!("{}{:04}{:02}{:02}{:03}", area, year, month, day, seq % 1000);
    let w = [7, 9, 10, 5, 8, 4, 2, 1, 6, 3, 7, 9, 10, 5, 8, 4, 2];
    let code = ['1', '0', 'X', '9', '8', '7', '6', '5', '4', '3', '2'];
    let mut sum = 0u32;
    for (i, c) in body.chars().enumerate() {
        sum += c.to_digit(10).unwrap_or(0) * w[i];
    }
    format!("{}{}", body, code[(sum % 11) as usize])
}

pub fn generate(out: &Path, rows: usize) -> Result<()> {
    let txt_dir = out.join("txt");
    let sql_dir = out.join("sql");
    std::fs::create_dir_all(&txt_dir)?;
    std::fs::create_dir_all(&sql_dir)?;

    let mut r = Rng(0x9E3779B97F4A7C15);
    let mut names: Vec<String> = Vec::new();
    for s in SURNAME {
        for g in GIVEN {
            names.push(format!("{s}{g}"));
        }
    }
    // 赵六 高频出现（同名不同人）
    for _ in 0..40 {
        names.push("赵六".to_string());
    }

    let mut f_labeled = std::io::BufWriter::new(std::fs::File::create(txt_dir.join("labeled.txt"))?);
    let mut f_csv = std::io::BufWriter::new(std::fs::File::create(txt_dir.join("table_nodesc.csv"))?);
    let mut f_sql = std::io::BufWriter::new(std::fs::File::create(sql_dir.join("dump.sql"))?);

    writeln!(f_sql, "-- dump generated for pii-graph demo")?;
    writeln!(f_sql, "SET NAMES utf8mb4;")?;
    writeln!(
        f_sql,
        "CREATE TABLE `person` (\n  `id` int NOT NULL,\n  `姓名` varchar(32),\n  `家庭成员` varchar(128),\n  `身份证号` varchar(20),\n  `联系电话` varchar(32),\n  `家庭地址` varchar(200),\n  `工作地址` varchar(200),\n  `邮政编码` varchar(8),\n  `经办人` varchar(32),\n  PRIMARY KEY (`id`)\n) ENGINE=InnoDB;"
    )?;
    writeln!(f_csv, "姓名,家庭成员,身份证,电话,地址,邮编,经办人")?;

    for i in 0..rows {
        let name = r.pick(&names).to_string();
        let family: Vec<String> = (0..r.n(3)).map(|_| r.pick(&names).to_string()).collect();
        let fam = family.join("、");
        let id = idcard(&mut r, i as u64);
        let ph1 = phone(&mut r);
        let ph2 = if r.n(4) == 0 { landline(&mut r) } else { phone(&mut r) };
        let addr = chengdu_addr(&mut r);
        let work = if r.n(3) == 0 { chengdu_addr(&mut r) } else { String::new() };
        let postal = format!("6100{:02}", r.n(100));
        let agent = r.pick(AGENTS).to_string();

        // 1/7 的行用标签式写法，并掺入全角字符
        if i % 7 == 0 {
            let name_disp = if i % 21 == 0 { name.replace("李", "李　") } else { name.clone() };
            writeln!(
                f_labeled,
                "姓名：{} 家庭成员：{} 身份证：{} 电话：{} 家庭地址：{} 邮编：{} 经办人：{}",
                name_disp, fam, id, ph1, addr, postal, agent
            )?;
            if !work.is_empty() {
                writeln!(f_labeled, "姓名：{} 身份证：{} 工作地址：{} 联系电话：{}", name, id, work, ph2)?;
            }
        } else {
            // CSV（无表头的前 200 行用来测试列嗅探）
            writeln!(
                f_csv,
                "{},{},{},{},{},{},{}",
                name,
                fam,
                if i % 11 == 0 { id.replace("X", "x") } else { id.clone() },
                if i % 5 == 0 { format!("+86 {}", ph1) } else { ph1.clone() },
                addr,
                postal,
                agent
            )?;
        }

        if i % 50 == 0 {
            writeln!(
                f_sql,
                "INSERT INTO `person` (`id`,`姓名`,`家庭成员`,`身份证号`,`联系电话`,`家庭地址`,`邮政编码`,`经办人`) VALUES ({}, '{}', '{}', '{}', '{}', '{}', '{}', '{}');",
                i, name, fam, id, ph1, addr, postal, agent
            )?;
        }
        // 兜底：能让大多数行都进 SQL
        if i % 17 == 0 {
            writeln!(
                f_sql,
                "INSERT INTO person VALUES ({}, '{}', '{}', '{}', '{}', '{}', '', '{}'), ({}, '{}', '', '{}', '{}', '{}', '{}', '{}');",
                i, name, fam, id, ph1, addr, agent,
                i, if family.is_empty() { name.clone() } else { family[0].clone() }, id, ph2, work, postal, agent
            )?;
        }
    }
    f_labeled.flush()?;
    f_csv.flush()?;
    f_sql.flush()?;
    Ok(())
}

// ============ 真实结构基准数据：按「户」生成，重复度接近人口/卡口数据 ============
//
// 一行一个人；同一户共用地址、座机、邮编；家人姓名互相出现；
// 工作地址从固定池里取（约 40 人一处）；身份证/手机基本唯一。
// 这样得到的「去重率 / 节点数 / 边数」才有参考价值。

pub fn generate_flat(out: &Path, rows: usize, name: &str) -> Result<()> {
    std::fs::create_dir_all(out)?;
    let path = out.join(format!("{name}.txt"));
    let mut f = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(&path)?);
    let mut r = Rng(0x2545F4914F6CDD1D);

    let mut names: Vec<String> = Vec::new();
    for s in SURNAME {
        for g in GIVEN {
            names.push(format!("{s}{g}"));
        }
    }
    for _ in 0..40 {
        names.push("赵六".to_string());
    }

    // 工作地址池：rows/40 个，平均 40 人共用
    let n_work = (rows / 40).max(10);
    let mut work_pool: Vec<String> = Vec::with_capacity(n_work);
    for _ in 0..n_work {
        work_pool.push(format!(
            "四川省成都市{}{}{}号{}写字楼{}层",
            r.pick(DISTRICTS),
            r.pick(ROADS),
            r.n(500) + 1,
            r.pick(COMM),
            r.n(30) + 1
        ));
    }

    let mut written = 0usize;
    let mut seq: u64 = 0;
    while written < rows {
        // 一户
        let addr = chengdu_addr(&mut r);
        let postal = format!("6100{:02}", r.n(100));
        let land = landline(&mut r);
        let n_mem = 3 + r.n(5) as usize; // 3..7 人
        let mut members: Vec<(String, String, String)> = Vec::new(); // name, idcard, phone
        for _ in 0..n_mem {
            seq += 1;
            let nm = r.pick(&names).to_string();
            let id = idcard(&mut r, seq);
            let ph = if r.n(100) < 65 { phone(&mut r) } else { land.clone() };
            members.push((nm, id, ph));
        }
        for (k, (nm, id, ph)) in members.iter().enumerate() {
            if written >= rows {
                break;
            }
            // 家庭成员字段：本户其他人的名字，1~3 个
            let mut fam: Vec<String> = Vec::new();
            for j in 0..n_mem {
                if j == k || fam.len() >= 3 {
                    continue;
                }
                if r.n(10) < 8 {
                    fam.push(members[j].0.clone());
                }
            }
            let work = if r.n(100) < 55 { r.pick(&work_pool).clone() } else { String::new() };
            let agent = r.pick(AGENTS).to_string();
            writeln!(
                f,
                "{}|{}|{}|{}|{}|{}|{}|{}",
                nm,
                fam.join("、"),
                id,
                ph,
                addr,
                if work.is_empty() { addr.clone() } else { work },
                postal,
                agent
            )?;
            written += 1;
        }
    }
    f.flush()?;
    Ok(())
}
