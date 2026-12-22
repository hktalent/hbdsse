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

/// 这个串过 `norm_text` 之后会不会变？不会变就別分配 —— 热路径上每个值都要问一次。
///
/// `norm_text` 只干三件事：全角转半角、制表/换行转空格、归并空白 + trim。
/// 纯 ASCII 且无连续空格、无控制字符、无首尾空白时它返回的就是原串。
#[inline]
pub fn needs_norm(s: &str) -> bool {
    let b = s.as_bytes();
    if b.is_empty() {
        return false;
    }
    if b[0] == b' ' || b[b.len() - 1] == b' ' {
        return true;
    }
    let mut prev_space = false;
    let mut i = 0usize;
    while i < b.len() {
        let c = b[i];
        if c == b' ' {
            if prev_space {
                return true;
            }
            prev_space = true;
            i += 1;
            continue;
        }
        prev_space = false;
        if c == b'\t' || c == b'\r' || c == b'\n' {
            return true;
        }
        if c < 0x80 {
            i += 1;
            continue;
        }
        // 多字节：只有全角区（U+FF01..=U+FF5E）和全角空格（U+3000）会被改写
        let rest = &s[i..];
        let ch = match rest.chars().next() {
            Some(c) => c,
            None => break,
        };
        if matches!(ch, '\u{FF01}'..='\u{FF5E}' | '\u{3000}') {
            return true;
        }
        i += ch.len_utf8();
    }
    false
}

/// 需要规范化就规范化，不需要就直接借原串（省掉一次 String 分配）。
#[inline]
pub fn norm_text_cow(s: &str) -> std::borrow::Cow<'_, str> {
    if needs_norm(s) {
        std::borrow::Cow::Owned(norm_text(s))
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

pub fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x20000..=0x2FA1F)
}

/// 姓名归一化：保留汉字 + 间隔号「·」+ 尾部重名序号。
///
/// 两件事必须同时成立，以前只做到了后者：
/// 1. 导出系统会给重名加序号（张0 / 张1 / 赵六2），数字不能一律扔掉——
///    否则几十万个不同的人会被合并成同一个「张」。
/// 2. 但「C1010251006363」「110101」这类编码不是名字。以前只要是"字母数字混合"
///    就收，结果图上冒出大量名为 C1010… 的假人，把真实关系搅乱。
/// 现在的规则：数字只允许出现在末尾（重名序号），且前面必须是汉字；拉丁字母只在
/// 纯外文名里出现，汉字与拉丁字母混排一律不收（那是编码/拼接残留）。
pub fn norm_name(s: &str) -> Option<String> {
    let t = norm_text(s);
    if t.is_empty() {
        return None;
    }
    let mut out = String::new();
    let (mut cjk, mut lat, mut digit) = (0usize, 0usize, 0usize);
    for ch in t.chars() {
        if is_cjk(ch) {
            out.push(ch);
            cjk += 1;
        } else if ch == '·' || ch == '•' {
            out.push('·');
        } else if ch.is_ascii_alphabetic() {
            out.push(ch);
            lat += 1;
        } else if ch.is_ascii_digit() {
            out.push(ch);
            digit += 1;
        }
    }
    if out.is_empty() {
        return None;
    }
    // 纯外文名：两个字母以上才收
    if lat > 0 {
        if cjk > 0 || digit > 0 {
            return None;
        }
        return if (2..=40).contains(&lat) { Some(out) } else { None };
    }
    if cjk == 0 {
        return None; // 纯数字：电话 / 编码，不是名字
    }
    if cjk > 12 {
        return None;
    }
    if digit > 0 {
        // 重名序号只能贴在末尾：「张0」「张2599」可以，「1张3」「C1010251006363」不行
        let trailing = out.chars().rev().take_while(|c| c.is_ascii_digit()).count();
        if trailing != digit {
            return None;
        }
    }
    // 组织/机构名不是人：这类值留在图上会让"同名多少人"完全失真
    const ORG_KW: [&str; 26] = [
        "公司", "工厂", "学校", "学院", "医院", "银行", "酒店", "宾馆", "超市", "商店", "门市",
        "药房", "药店", "事务所", "中心", "委员会", "办事处", "派出所", "大队", "支队", "集团",
        "有限", "大厦", "公寓", "小区", "工地",
    ];
    if ORG_KW.iter().any(|k| out.contains(k)) {
        return None;
    }
    Some(out)
}

/// 当前年份（只用于「身份证年龄是否过百」这类粗校验，不需要精确到日）
pub fn now_year() -> u32 {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    1970 + (secs / 31_556_952) as u32
}

fn is_leap(y: u32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in(y: u32, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => if is_leap(y) { 29 } else { 28 },
        _ => 0,
    }
}

/// 出生日期是否真实，且年龄在 0~100 岁之间。
/// 「不足百岁」是数据里的强约定：超出范围的年月日几乎都是占位值或导出错误。
pub fn birth_ok(y: u32, m: u32, d: u32) -> bool {
    if !(1900..=now_year()).contains(&y) || !(1..=12).contains(&m) || d < 1 || d > days_in(y, m) {
        return false;
    }
    now_year() - y <= 100
}

/// 座机号（去掉符号后的纯数字）是否像真号码：
/// 区号必须是 010 / 02x / 0[3-9]xx，号码 7~8 位、不以 0 开头、不是全同位。
/// 以前任何「0 开头的 10~12 位」都收，于是 0100002961 这种单位编码也变成了电话。
pub fn landline_ok(d: &str) -> bool {
    let b = d.as_bytes();
    if b.is_empty() || b[0] != b'0' || !b.iter().all(|c| c.is_ascii_digit()) {
        return false;
    }
    let area = if d.starts_with("010") || d.starts_with("02") {
        3
    } else if b.len() >= 4 && (b'3'..=b'9').contains(&b[1]) {
        4
    } else {
        return false;
    };
    if d.len() <= area {
        return false;
    }
    let num = &d[area..];
    if !(7..=8).contains(&num.len()) || num.starts_with('0') {
        return false;
    }
    let first = num.as_bytes()[0];
    !num.bytes().all(|c| c == first)
}

/// 电话归一化：统一成「纯数字」形态
/// - 手机：11 位，1 开头
/// - 座机：0 开头带区号（10~12 位）；或 7~8 位无区号
/// 8 位数字长得像「YYYYMMDD」（年份限定 1900–2099，月日给得出来）。
/// 用途：分辨「8 位裸数字是座机还是日期」。日期一律不当电话——
/// 否则 `20050428` / `20320825` 这种日期会变成几百万条边的假号码节点，
/// 把毫无关系的人连成一片。
pub fn date_like8(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 8 || !b.iter().all(|c| c.is_ascii_digit()) {
        return false;
    }
    let y: u32 = s[0..4].parse().unwrap_or(0);
    let m: u32 = s[4..6].parse().unwrap_or(0);
    let d: u32 = s[6..8].parse().unwrap_or(0);
    // 9999 是导出系统里的"永不过期"哨兵值（99991231），同样是日期不是电话
    ((1900..=2099).contains(&y) || y == 9999) && (1..=12).contains(&m) && (1..=31).contains(&d)
}

pub fn norm_phone(s: &str) -> Option<(String, bool)> {
    // 快速拒绝：一个数字都没有，就不可能是号码。
    // 热路径上大量值是姓名/地址/纯汉字，先花一趟扫描省掉后面的两次分配。
    // 注意全角数字（０-９ = EF BC 90..99）过 norm_text 之后会变成号码，不能在这里误杀。
    let b = s.as_bytes();
    if !b.iter().any(|x| x.is_ascii_digit())
        && !b.windows(3).any(|w| w[0] == 0xEF && w[1] == 0xBC && (0x90..=0x99).contains(&w[2]))
    {
        return None;
    }
    let t = norm_text_cow(s);
    let t = t.as_ref();
    if numeric_artifact(t) {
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
        // 8 位日期不是座机：出生日期、办证日期天天出现在表格里，
        // 认成号码会造出「20050428」「99991231」这种几百万条边的假电话节点
        if date_like8(&digits) {
            return None;
        }
        // 未带区号的座机：不能是 0000000 / 8888888 这种同位数
        let first = digits.as_bytes()[0];
        if !digits.bytes().all(|c| c == first) {
            return Some((digits, false));
        }
        return None;
    }
    if (10..=12).contains(&digits.len()) && landline_ok(&digits) {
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

/// 身份证前两位是不是真实存在的省级行政区划代码。
/// 占位号（00…、99…）和"把两个号拼起来"的产物大多过不了这一关。
pub fn province_ok(code2: &str) -> bool {
    const P: [&str; 35] = [
        "11", "12", "13", "14", "15", "21", "22", "23", "31", "32", "33", "34", "35", "36", "37",
        "41", "42", "43", "44", "45", "46", "50", "51", "52", "53", "54", "61", "62", "63", "64",
        "65", "71", "81", "82", "91",
    ];
    P.contains(&code2)
}

/// 18/15 位身份证的「地区 + 生日」是否说得通：省码存在、日期真实、年龄不超过 100 岁。
pub fn id_geo_birth_ok(id: &str) -> bool {
    if id.len() < 14 || !province_ok(&id[0..2]) {
        return false;
    }
    let y: u32 = id[6..10].parse().unwrap_or(0);
    let m: u32 = id[10..12].parse().unwrap_or(0);
    let d: u32 = id[12..14].parse().unwrap_or(0);
    birth_ok(y, m, d)
}

/// 手机号段的"已分配"表（工信部《电信网码号资源》公示的前三位）。
///
/// **这张表只用于可选收紧（`--phone-segments on`），默认不拿它当过滤器。**
/// 原因：号段一直在增。2026-01 广电拿到 1610（第四家运营商的第二个网号），
/// 2026 年第 16/17/18 批又批了新的公众移动通信网网号；154/164/194 目前是预留，
/// 随时可能启用。拿一张会过期的表去丢数据，新放号的真人会被当成脏号丢掉。
/// 默认只做结构判定（11 位、1 开头、第二位 3–9），这些号段全部放行。
pub fn mobile_prefix_ok(p3: u16) -> bool {
    matches!(
        p3,
        130..=139      // 联通 130-132 / 移动 134-139（1349 卫星）
            | 145..=149 // 联通 145、移动 147/148、电信 149
            | 150..=153
            | 155..=159
            | 161       // 广电 1610（2026-01 批）、卫星 1619
            | 162       // 电信转售
            | 165..=167 // 移动转售 165、联通 166（5G）、联通转售 167
            | 170..=179 // 转售 170/171、移动 172/178、电信 173、卫星 1740-1745、联通 175/176
            | 180..=189
            | 190..=193 // 广电 192
            | 195..=199 // 联通 196、移动 195/197/198、电信 199
    )
}

/// 手机号的"结构"判定：11 位、1 开头、第二位 3–9。
/// 这是默认标准 —— 不查号段表，所以新号段不会被误杀。
pub fn mobile_strict_ok(d: &str) -> bool {
    let b = d.as_bytes();
    if b.len() != 11 || !b.iter().all(|c| c.is_ascii_digit()) {
        return false;
    }
    b[0] == b'1' && (b'3'..=b'9').contains(&b[1])
}

/// 可选收紧：结构合法 **且** 号段在已分配表里。号码里的 154/164/194 这些预留号段会被丢掉，
/// 只有你确认自己的数据源不可能出现新号段时才该开。
pub fn mobile_segment_ok(d: &str) -> bool {
    if !mobile_strict_ok(d) {
        return false;
    }
    let b = d.as_bytes();
    let p3 = (b[0] - b'0') as u16 * 100 + (b[1] - b'0') as u16 * 10 + (b[2] - b'0') as u16;
    mobile_prefix_ok(p3)
}

/// 严格身份证判定：必须是 18 位且校验位正确、生日真实、省码存在；
/// 15 位老号折算后同样要求生日/省码合理（老号本身没有校验位）。
/// 14–22 位的"脏号"一律不认 —— 它们既不是有效证件号，也不足以唯一定位一个人。
pub fn id_strict_ok(id: &str) -> bool {
    if id.len() == 18 {
        return id_checksum_ok(id) && id_geo_birth_ok(id);
    }
    if id.len() == 15 && id.bytes().all(|c| c.is_ascii_digit()) {
        let mut full = String::with_capacity(18);
        full.push_str(&id[0..6]);
        full.push_str("19");
        full.push_str(&id[6..15]);
        return id_geo_birth_ok(&full);
    }
    false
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
        // 地区码/生日/年龄说不通的号不是人：51010000000000、510104209901011234 这类
        // 占位值一旦入图，会把成百上千条无关记录连到同一个"人"上
        if !id_geo_birth_ok(&id) {
            return None;
        }
        return Some((id, ok));
    }
    if id.len() == 15 && id.chars().all(|c| c.is_ascii_digit()) {
        // 15 位老号：生日 19YYMMDD，同样要求真实且不足百岁
        let mut full = String::with_capacity(18);
        full.push_str(&id[0..6]);
        full.push_str("19");
        full.push_str(&id[6..15]);
        if !id_geo_birth_ok(&full) {
            return None;
        }
        return Some((id, true));
    }
    // 真实语料里有 14–22 位的脏号码（拼接了前缀、或导出系统自己加位）。
    // 以前会「取后 18 位」，这会把两个不同的人截成同一个号 —— 那是灾难。
    // 现在原样保留，长度在 14–22 且至少一位数字就收。
    if (14..=22).contains(&id.len()) && id.chars().all(|c| c.is_ascii_digit()) {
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
    // 有的脏数据把整段 HTML/文档正文塞进地址列（几十 KB），既不是地址，
    // 也会让按 u16 存键长的 run/job 文件长度截断，进而把后续记录读歪。
    if out.chars().count() > 512 {
        return None;
    }
    if out.chars().count() >= 4 && out.chars().any(is_cjk) {
        Some(out)
    } else {
        None
    }
}

/// 地址关键词计数：用来判断"这串东西是地址，不是人名"。
/// 「号/栋/单元/室」这类词只要出现两个以上，就绝不可能是一个人名。
pub fn addr_kw_count(s: &str) -> usize {
    // 纯 ASCII 不可能含中文地址关键词（导出的系统表里绝大多数值是 '1'、'2018-12-05'）。
    // 一趟 is_ascii 就能把这批值挡在 20 次子串搜索之外。
    if s.is_ascii() {
        return 0;
    }
    // 单趟扫字符，命中就打一位；最后 popcount + 两个双字词。
    // 和原来「20 次 str::contains」等价：`街`/`街道`、`单元` 依旧各算一个关键词。
    const SINGLE: [char; 18] = [
        '省', '市', '区', '县', '镇', '乡', '街', '路', '巷', '弄', '村', '组', '队', '号',
        '栋', '幢', '楼', '室',
    ];
    let mut mask = 0u32;
    for ch in s.chars() {
        if !crate::normalize::is_cjk(ch) {
            continue;
        }
        if let Some(i) = SINGLE.iter().position(|c| *c == ch) {
            mask |= 1 << i;
            if mask.count_ones() as usize == SINGLE.len() {
                break; // 已经全中，不用再扫
            }
        }
    }
    let mut n = mask.count_ones() as usize;
    if s.contains("街道") {
        n += 1;
    }
    if s.contains("单元") {
        n += 1;
    }
    n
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
    fn mobile_prefix_gate() {
        // 已分配号段
        for p in [130u16, 138, 145, 149, 150, 153, 155, 159, 162, 165, 166, 167, 170, 173, 178, 180, 185, 189, 190, 193, 195, 199] {
            assert!(mobile_prefix_ok(p), "{p} 是已分配号段");
        }
        // 161 已分配（广电 1610、卫星 1619），不算未分配
        assert!(mobile_prefix_ok(161));
        // 未分配：154/160/163/164/168/169/194
        for p in [154u16, 160, 163, 164, 168, 169, 194] {
            assert!(!mobile_prefix_ok(p), "{p} 不该算手机号段");
        }
        assert!(mobile_strict_ok("13900000001"));
        assert!(mobile_strict_ok("19912345678"));
        // 结构判定不看号段：预留号段/新批号段一律放行，否则新放号的真人会被误杀
        assert!(mobile_strict_ok("15400000001"), "154 是预留，但结构合法，默认放行");
        assert!(mobile_strict_ok("16100000001"), "广电 1610 是 2026 年新批号段");
        assert!(mobile_strict_ok("19400000001"), "194 是预留，结构合法");
        assert!(!mobile_strict_ok("1390000000"), "10 位不是手机号");
        assert!(!mobile_strict_ok("23900000001"), "不是 1 开头");
        assert!(!mobile_strict_ok("12400000001"), "第二位 2 不在 3-9");

        // 可选收紧才查号段表
        assert!(mobile_segment_ok("13900000001"));
        assert!(mobile_segment_ok("16100000001"), "1610 已批给广电");
        assert!(!mobile_segment_ok("15400000001"), "154 尚未分配");
        assert!(!mobile_segment_ok("19400000001"), "194 尚未分配");
    }

    #[test]
    fn dates_are_not_phones() {
        // 8 位日期是表格里最常见的噪声（出生日期 / 办证日期 / 业务日期），
        // 当成电话会造出千万级的假号码节点
        for d in ["20050428", "20320825", "19900101", "99991231", "20181205"] {
            assert!(date_like8(d), "{d} 应该认出是日期形态");
            assert!(norm_phone(d).is_none(), "{d} 被当成电话了");
        }
        // 真座机照旧：8 位不带区号、7 位、带区号的都要认
        assert_eq!(norm_phone("86661234").map(|x| x.1), Some(false));
        assert_eq!(norm_phone("02886661234").map(|x| x.1), Some(false));
        assert_eq!(norm_phone("8666123").map(|x| x.1), Some(false));
        // 11 位手机不受影响
        assert_eq!(norm_phone("13900000001").map(|x| x.1), Some(true));
    }

    #[test]
    fn strict_id_gate() {
        // 校验位算出来的合法号
        assert!(id_strict_ok("510104195503078218"));
        // 只改校验位 → 不过
        assert!(!id_strict_ok("510104195503078219"));
        // 14–22 位的脏号一律不认
        assert!(!id_strict_ok("51010419550307"));
        assert!(!id_strict_ok("5101041955030782188"));
        // 15 位老号：折成 18 位后生日/省码要合理
        assert!(id_strict_ok("510104550307821"));
        assert!(!id_strict_ok("990104550307821"), "不存在的省码");
    }

    #[test]
    fn t_id() {
        assert!(id_checksum_ok("11010519491231002X"));
        assert!(norm_id("110105194912310021").is_some());
        assert!(norm_id("110105194912310021").unwrap().1 == false);
    }

    #[test]
    fn codes_are_not_names() {
        // 导出系统里的编码混进姓名列：以前只要是"字母数字混合"就收，图上全是假人
        assert!(norm_name("C1010251006363").is_none());
        assert!(norm_name("110101").is_none());
        assert!(norm_name("A123").is_none());
        // 但重名序号必须保留，否则几十万个不同的人会被合并成同一个「张」
        assert_eq!(norm_name("张0").as_deref(), Some("张0"));
        assert_eq!(norm_name("张2599").as_deref(), Some("张2599"));
        // 汉字 + 字母混排是拼接残留
        assert!(norm_name("李A").is_none());
        // 单位/机构名不是人
        assert!(norm_name("示例科技有限公司").is_none());
        assert!(norm_name("示例大厦").is_none());
        // 外文名照收
        assert_eq!(norm_name("John Smith").as_deref(), Some("JohnSmith"));
    }

    #[test]
    fn id_must_have_plausible_birth_and_region() {
        // 2099 年出生 / 120 岁 / 省码不存在：都不是身份证
        assert!(norm_id("510104209901011234").is_none());
        assert!(norm_id("510104189901011234").is_none());
        assert!(norm_id("990104199001011234").is_none());
        // 正常号照收
        assert!(norm_id("510104199001011231").is_some());
        // 15 位老号：生日同样要真实（生日 91 年 01 月 01 日 → 1991 年，收）
        assert!(norm_id("510104910101123").is_some());
    }

    #[test]
    fn landline_needs_real_area_code() {
        assert!(landline_ok("02885551234"));
        assert!(landline_ok("01012345678"));
        assert!(landline_ok("05711234567"));
        // 单位编码 / 假区号
        assert!(!landline_ok("0100002961"));
        assert!(!landline_ok("01112345678"));
        assert!(!landline_ok("0280000000"));
        assert!(norm_phone("0100002961").is_none());
        assert!(norm_phone("12345678901").is_none());
        assert_eq!(norm_phone("028-85551234").map(|(p, _)| p).as_deref(), Some("02885551234"));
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
        // 18 位但出生段全是 0（老库里混进来的占位号）不是人：前端的身份证过滤也靠这条口径
        assert!(norm_id("510104000000000128").is_none());
        assert!(norm_id("000000000000000000").is_none());
        assert!(norm_id("510104000001010128").is_none());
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

    #[test]
    fn absurd_long_address_is_rejected() {
        assert!(norm_addr("四川省成都市高新区中和街道新华3组").is_some());
        // 整段 HTML/文档正文被塞进地址列：必须丢弃，不能当实体键写进段文件
        let huge = "四川省成都市".repeat(200);
        assert!(norm_addr(&huge).is_none());
    }
}

/// 机构 / 单位名归一化。
///
/// 和 `norm_name` 的取向正好相反：`norm_name` 见到「公司/中心/学校」就拒收（那是人名列
/// 混进了机构），而这里专收机构 —— 公司名本来就是 8~40 个字的，长度上限必须放宽。
///
/// 判定靠「后缀」：`成都市示例建材有限公司`、`示例区第三小学`、`示例社区卫生服务中心`
/// 都算；`3栋501室`、`示例路12号` 这种地址尾缀不算（`室`/`号` 不在后缀表里）。
pub fn norm_org(s: &str) -> Option<String> {
    let t = norm_text(s);
    let t = t.trim();
    if t.is_empty() {
        return None;
    }
    let mut out = String::new();
    let mut cjk = 0usize;
    for ch in t.chars() {
        if is_cjk(ch) || ch == '（' || ch == '）' || ch == '(' || ch == ')' {
            out.push(ch);
            if is_cjk(ch) {
                cjk += 1;
            }
        } else if ch.is_ascii_alphanumeric() || ch == '-' || ch == '·' {
            out.push(ch);
        } else if ch.is_whitespace() {
            continue;
        }
    }
    // 去掉结尾的括号注释：`示例省示例地质局(机关)` → `示例省示例地质局`
    if out.ends_with(')') || out.ends_with('）') {
        if let Some(i) = out.rfind('(').or_else(|| out.rfind('（')) {
            out.truncate(i);
            cjk = out.chars().filter(|&c| is_cjk(c)).count();
        }
    }
    if cjk < 2 {
        return None;
    }
    if out.chars().count() > 80 {
        return None;
    }
    // 长后缀（≥2 字）优先：先按长后缀匹配，避免「分公司」被拆成「司」
    const LONG: [&str; 34] = [
        "有限公司", "分公司", "公司", "集团", "工厂", "学校", "学院", "大学", "中学", "小学",
        "幼儿园", "医院", "卫生院", "服务中心", "中心", "研究院", "研究所", "事务所", "工作室",
        "合作社", "信用社", "银行", "协会", "商会", "基金会", "委员会", "管理处", "办事处",
        "服务站", "门市部", "超市", "商场", "酒店", "宾馆",
    ];
    // 单字后缀风险高（「室」「号」绝不能在表里），只留机构意味明确的
    const SHORT: [&str; 17] = [
        "局", "所", "站", "队", "馆", "厅", "署", "店", "厂", "院", "园", "场", "部", "社", "行",
        "会", "处",
    ];
    if LONG.iter().any(|k| out.ends_with(k)) {
        return Some(out);
    }
    // 单字后缀：要求整体够长并且不含门牌号数字。
    // 地址几乎一定带数字（`…12号`），机构名几乎一定不带（`示例区第三小学` 不含阿拉伯数字），
    // 这条能挡住「示例路12号院」被当成机构。
    let has_digit = t.chars().any(|c| c.is_ascii_digit());
    if cjk >= 5 && !has_digit && SHORT.iter().any(|k| out.ends_with(k)) {
        return Some(out);
    }
    None
}

#[cfg(test)]
mod org_tests {
    use super::*;

    #[test]
    fn org_names_are_kept() {
        assert_eq!(
            norm_org("成都市示例建材有限公司").as_deref(),
            Some("成都市示例建材有限公司")
        );
        assert_eq!(norm_org("示例区第三小学").as_deref(), Some("示例区第三小学"));
        assert_eq!(
            norm_org("示例社区卫生服务中心").as_deref(),
            Some("示例社区卫生服务中心")
        );
        assert_eq!(norm_org("示例市示例运输车队").as_deref(), Some("示例市示例运输车队"));
    }

    #[test]
    fn addresses_are_not_orgs() {
        assert!(norm_org("示例市示例区示例路12号3栋2单元501室").is_none());
        assert!(norm_org("示例路12号").is_none());
        assert!(norm_org("张三").is_none());
        assert!(norm_org("13900000001").is_none());
    }
}
