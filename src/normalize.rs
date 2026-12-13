//! 数据清洗与校验：全角转半角、姓名/电话/身份证/地址/邮编归一化 + 校验位。

/// 全角转半角 + 去首尾空白 + 归并空白
pub fn norm_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_space = false;
    for ch in s.chars() {
        let c = match ch {
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(ch as u32 - 0xFEE0).unwrap_or(ch),
            '\u{3000}' => ' ',
            '\t' | '\r' | '\n' => ' ',
            other => other,
        };
        if c == ' ' {
            if !last_space && !out.is_empty() {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(c);
            last_space = false;
        }
    }
    out.trim().to_string()
}

pub fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x20000..=0x2FA1F)
}

/// 姓名归一化：保留汉字/字母/数字/间隔号「·」，去掉空格与标点。
///
/// 必须保留数字：导出系统会给重名加序号（张0 / 张1 / 赵六2），
/// 以前把数字当噪声扔掉，几十万个不同的人会被合并成同一个「张」。
pub fn norm_name(s: &str) -> Option<String> {
    let mut out = String::new();
    for ch in norm_text(s).chars() {
        if is_cjk(ch) || ch == '·' || ch == '•' || ch.is_ascii_alphanumeric() {
            out.push(if ch == '•' { '·' } else { ch });
        }
    }
    let len = out.chars().count();
    if !(1..=20).contains(&len) {
        return None;
    }
    // 纯数字 / 纯字母撇开：那是电话或编码，不是名字（"李" 这种单字要保留）
    let all_digit = out.chars().all(|c| c.is_ascii_digit());
    if all_digit {
        return None;
    }
    if out.chars().all(|c| c.is_ascii_alphabetic()) && len > 1 {
        // 全拼名字也收，但 "abc" 这种太短的噪声不要
        return Some(out);
    }
    Some(out)
}

/// 电话归一化：统一成「纯数字」形态
/// - 手机：11 位，1 开头
/// - 座机：0 开头带区号（10~12 位）；或 7~8 位无区号
pub fn norm_phone(s: &str) -> Option<(String, bool)> {
    let t = norm_text(s);
    if numeric_artifact(&t) {
        return None; // 1.38E10 之类，原号已经不可恢复
    }
    let mut digits: String = t.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    // 去掉国际区号
    for p in ["0086", "086", "86"] {
        if digits.len() > p.len() + 6 && digits.starts_with(p) {
            digits = digits[p.len()..].to_string();
            break;
        }
    }
    if digits.len() == 11 && digits.starts_with('1') {
        let second = digits.as_bytes()[1] as char;
        if ('3'..='9').contains(&second) {
            return Some((digits, true)); // 手机
        }
    }
    if (7..=8).contains(&digits.len()) {
        return Some((digits, false)); // 未带区号的座机
    }
    if (10..=12).contains(&digits.len()) && digits.starts_with('0') {
        return Some((digits, false)); // 带区号座机
    }
    // 400/800 客服号：只有这两个前缀的 9–12 位才可能是企业客服号。
    // 其它 9–12 位纯数字不是电话（如单位/地区编码 1000002961），
    // 以前一律当电话，会在图上形成几百万条边的垃圾节点，把无关的人连在一起。
    if (9..=12).contains(&digits.len())
        && (digits.starts_with("400") || digits.starts_with("800"))
    {
        return Some((digits, false));
    }
    None
}

/// 18 位身份证校验（ISO 7064 MOD 11-2）
pub fn id_checksum_ok(id: &str) -> bool {
    if id.len() != 18 {
        return false;
    }
    let w = [7, 9, 10, 5, 8, 4, 2, 1, 6, 3, 7, 9, 10, 5, 8, 4, 2];
    let code = ['1', '0', 'X', '9', '8', '7', '6', '5', '4', '3', '2'];
    let bytes = id.as_bytes();
    let mut sum = 0u32;
    for i in 0..17 {
        let d = match bytes[i] {
            b @ b'0'..=b'9' => (b - b'0') as u32,
            _ => return false,
        };
        sum += d * w[i];
    }
    let expect = code[(sum % 11) as usize];
    let last = bytes[17] as char;
    last.to_ascii_uppercase() == expect
}

/// 身份证归一化：支持 15 位旧号、18 位（末位 X 大写）；
/// 返回 (号码, 校验位是否通过)
/// 文本形态的"数字痕迹"：小数点、科学计数法。
///
/// 我们的语料约定全是文本，所以出现这些就说明某个系统把浮点格式化后写进了文本字段
/// —— `5.1010419900101E+17` 原值早就不在了，拿它当身份证/电话的键会把不同的人
/// 粘成一个。这类值只能是噪声。
fn numeric_artifact(t: &str) -> bool {
    let b = t.as_bytes();
    for i in 0..b.len() {
        if b[i] == b'.' && i > 0 && i + 1 < b.len() && b[i - 1].is_ascii_digit() && b[i + 1].is_ascii_digit()
        {
            return true;
        }
        if (b[i] == b'E' || b[i] == b'e') && i > 0 && b[i - 1].is_ascii_digit() {
            if let Some(n) = b.get(i + 1) {
                if n.is_ascii_digit() || *n == b'+' || *n == b'-' {
                    return true;
                }
            }
        }
    }
    false
}

/// id[start..start+11] 是不是一个合法手机号（1[3-9] 开头 11 位数字）
fn mobile_at(s: &str, start: usize) -> bool {
    let b = s.as_bytes();
    if start + 11 > b.len() {
        return false;
    }
    let w = &b[start..start + 11];
    w.iter().all(|c| c.is_ascii_digit()) && w[0] == b'1' && (b'3'..=b'9').contains(&w[1])
}

pub fn norm_id(s: &str) -> Option<(String, bool)> {
    let t = norm_text(s);
    if numeric_artifact(&t) {
        return None; // "510104199001011231.0" / "5.101E+17" 都是丢过精度的值
    }
    // 带时间分隔符的是日期时间（"1974-02-2400:00:00.0"），去掉符号后正好 15 位数字，
    // 曾被当成 15 位老身份证，把同一个人拆成多条记录。身份证里不会出现 ':'。
    if t.contains(':') {
        return None;
    }
    let mut id: String = t
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if id.len() == 18 && id.chars().all(|c| c.is_ascii_digit() || c == 'X') {
        let ok = id_checksum_ok(&id);
        // 精度丢失的身份证号必须丢掉，不能入库。
        // Excel/Navicat 把 18 位号存成 double 时只剩 15~16 位有效数字，
        // 末位被四舍五入成 0000 —— 成百上千个不同的人会塌缩成同一个字符串，
        // 一旦它变成图上的锚点，就会把毫无关系的人连成一片（"查谁都是错的"）。
        // 校验位不过 + 尾部至少 4 个 0，几乎可以断定就是这个情况。
        if !ok && id.ends_with("0000") {
            return None;
        }
        return Some((id, ok));
    }
    if id.len() == 15 && id.chars().all(|c| c.is_ascii_digit()) {
        return Some((id, true));
    }
    // 真实语料里有 14–22 位的脏号码（拼接了前缀、或导出系统自己加位）。
    // 以前会「取后 18 位」，这会把两个不同的人截成同一个号 —— 那是灾难。
    // 现在原样保留，长度在 14–22 且至少一位数字就收。
    if (14..=22).contains(&id.len()) && id.chars().any(|c| c.is_ascii_digit()) {
        // 两个号码拼在一格（13900001655/028-86660000 → 22 位数字）会走到这里，
        // 变成一个根本不存在的人。开头就是手机号、又长到 20 位以上的，一律不认。
        if id.len() >= 20 && mobile_at(&id, 0) {
            return None;
        }
        // 地区/行政区划编码（如 51010000000000）也是 14 位纯数字，末位一长串 0。
        // 把它当身份证会让几百万人连到同一个"人"上，进而把地址/电话拆错。
        // 真实证件号（含脏号）几乎不会以 6 个以上的 0 结尾。
        let tail_zeros = id.chars().rev().take_while(|c| *c == '0').count();
        if tail_zeros >= 6 {
            return None;
        }
        return Some((id, false));
    }
    None
}

/// 地址归一化：去空白、统一标点、去掉"中国"前缀之类的噪声
pub fn norm_addr(s: &str) -> Option<String> {
    let t = norm_text(s);
    let mut out = String::new();
    for (i, ch) in t.chars().enumerate() {
        let c = match ch {
            '，' => ',',
            '。' => '.',
            '、' => ',',
            '（' | '）' | '(' | ')' => ' ',
            '"' | '\'' | '“' | '”' => ' ',
            _ => ch,
        };
        if c == ' ' {
            continue;
        }
        if i == 0 && c == ',' {
            continue;
        }
        out.push(c);
    }
    let out = out.trim_matches(',').to_string();
    let out = out
        .trim_start_matches("中华人民共和国")
        .trim_start_matches("中国")
        .to_string();
    if out.chars().count() >= 4 && out.chars().any(is_cjk) {
        Some(out)
    } else {
        None
    }
}

/// 地址关键词计数：用来判断"这串东西是地址，不是人名"。
/// 「号/栋/单元/室」这类词只要出现两个以上，就绝不可能是一个人名。
pub fn addr_kw_count(s: &str) -> usize {
    const KW: [&str; 20] = [
        "省", "市", "区", "县", "镇", "乡", "街道", "街", "路", "巷", "弄", "村", "组", "队",
        "号", "栋", "幢", "单元", "楼", "室",
    ];
    KW.iter().filter(|k| s.contains(*k)).count()
}

/// 拆分一格里放的多条地址。
/// 只按明确的列表分隔符切（, ， 、 ; ； |），**不按空格切** ——
/// 「示例路 12号 3栋 2单元 501号」是同一个地址，按空格切开就变成 4 个假地址，
/// 门牌号还会散落在不同实体上。
pub fn split_addrs(s: &str) -> Vec<&str> {
    s.split(|c| matches!(c, ',' | '，' | '、' | ';' | '；' | '|'))
        .map(|x| x.trim())
        .filter(|x| !x.is_empty())
        .collect()
}

/// 邮编：6 位数字，首位 0-9 且不能全 0
pub fn norm_postal(s: &str) -> Option<String> {
    let t = norm_text(s);
    // 守卫：输入本身必须是邮编形态（6 位数字，允许「邮编」前缀和少量分隔符），
    // 不能从一长串里"抽"数字 —— 否则「…11栋1单元401室」会被抽成 111401 当邮编。
    if t.chars().count() > 10 {
        return None;
    }
    let noise = t
        .chars()
        .filter(|c| !c.is_ascii_digit() && !matches!(c, ' ' | '-' | '邮' | '编' | ':' | '：'))
        .count();
    if noise > 0 {
        return None;
    }
    let digits: String = t.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() == 6 && digits != "000000" {
        Some(digits)
    } else {
        None
    }
}

/// 查询串的形态：判断它"本身是什么"，而不是把每种归一化都试一遍。
/// 纯数字（允许空格/横线/+括号）→ 数字型；含汉字 → 文本型。
pub fn is_digit_like(s: &str) -> bool {
    let t = norm_text(s);
    let mut any = false;
    for c in t.chars() {
        if c.is_ascii_digit() {
            any = true;
            continue;
        }
        if matches!(c, ' ' | '-' | '+' | '(' | ')' | '.') {
            continue;
        }
        return false;
    }
    any
}

/// 拆分一个字段里的多个值（家庭成员的多个姓名、多个电话、多个地址）
pub fn split_multi(s: &str) -> Vec<&str> {
    s.split(|c| matches!(c, ',' | '，' | '、' | ';' | '；' | '/' | '|' | ' ' | '　'))
        .map(|x| x.trim())
        .filter(|x| !x.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn t_phone() {
        assert_eq!(norm_phone("13800138000").unwrap(), ("13800138000".into(), true));
        assert_eq!(norm_phone("+86 138-0013-8000").unwrap(), ("13800138000".into(), true));
        assert_eq!(norm_phone("028-8888 6666").unwrap(), ("02888886666".into(), false));
        assert!(norm_phone("12345").is_none());
    }

    #[test]
    fn t_id() {
        assert!(id_checksum_ok("11010519491231002X"));
        assert!(norm_id("110105194912310021").is_some());
        assert!(norm_id("110105194912310021").unwrap().1 == false);
    }

    #[test]
    fn t_fullwidth() {
        assert_eq!(norm_text("张　三（成都）"), "张 三(成都)");
        assert_eq!(norm_name("张 三").unwrap(), "张三");
    }

    #[test]
    fn region_and_unit_codes_are_not_person_fields() {
        // 行政区划码：14 位、尾巴一串 0，不能当身份证
        assert!(norm_id("51010000000000").is_none());
        // 单位/地区编码：10 位纯数字，既不是手机也不是座机
        assert!(norm_phone("1000002961").is_none());
        // 400/800 客服号仍然认
        assert_eq!(norm_phone("4001234567").map(|(p, _)| p).as_deref(), Some("4001234567"));
        // 正常号码不受影响
        assert!(norm_id("510104199001011231").is_some());
        assert_eq!(norm_phone("13980016559").map(|(p, _)| p).as_deref(), Some("13980016559"));
        // 日期时间不是身份证（去符号后是 15 位数字，曾触发拆行）
        assert!(norm_id("1974-02-2400:00:00.0").is_none());
        assert!(norm_id("2018-12-0510:03:32.0").is_none());
    }
}

#[cfg(test)]
mod postal_guard {
    use super::*;

    #[test]
    fn postal_is_not_extracted_from_long_text() {
        assert_eq!(norm_postal("四川省成都市青羊区示例大道东三段示例花园小区11栋1单元401室"), None);
        assert_eq!(norm_postal("示例路12号3栋2单元501号"), None);
        assert_eq!(norm_postal("111401"), Some("111401".into()));
        assert_eq!(norm_postal("邮编：610000"), Some("610000".into()));
        assert_eq!(norm_postal("000000"), None);
    }

    #[test]
    fn drops_float_rounded_id() {
        // Excel/Navicat 把 18 位号存成 double 后末位被四舍五入成 0000，校验位必然不对
        assert!(norm_id("510104199001020000").is_none());
        // 真正合法的号照收（哪怕末尾恰好是 0000）
        assert!(norm_id("510104199001011231").is_some());
        // 校验位不对但不像浮点痕迹的，保留（真实语料很脏）
        assert!(norm_id("510104199001011234").is_some());
    }

    #[test]
    fn text_only_no_float_artifacts() {
        // 文本里出现 .0 / E+17 说明原值是浮点格式化出来的，不能当键
        assert!(norm_id("510104199001011231.0").is_none());
        assert!(norm_id("5.1010419900101E+17").is_none());
        assert!(norm_phone("1.3800000001E+10").is_none());
        assert!(norm_phone("13800000001.0").is_none());
        // 纯文本原样保留，前导 0 不能被吃掉
        assert_eq!(norm_postal("010000").as_deref(), Some("010000"));
        assert_eq!(norm_phone("010-12345678").map(|(p, _)| p).as_deref(), Some("01012345678"));
    }

    #[test]
    fn concatenated_phones_are_not_id_cards() {
        // 两个号码拼在一格，曾变成 22 位"身份证"，把毫无关系的人连成一片
        assert!(norm_id("1390000165502886660000").is_none());
        assert!(norm_id("13900001655/028-86660000").is_none());
        // 正常的 18 位号码照旧
        assert!(norm_id("510104199001011230").is_some());
    }
}
