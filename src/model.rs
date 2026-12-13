//! 领域模型：实体类型、边标记、节点/边记录。

pub const KIND_COUNT: usize = 6;

/// 实体类型。Family(家庭成员) 复用 Name，靠边标记区分，
/// 这样「同一个人在不同记录里既是当事人又是家属」天然合并成一个节点。
#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord)]
#[repr(u8)]
pub enum Kind {
    Name = 0,
    Phone = 1,
    IdCard = 2,
    Address = 3,
    Postal = 4,
    Agent = 5,
}

impl Kind {
    pub const ALL: [Kind; KIND_COUNT] = [
        Kind::Name,
        Kind::Phone,
        Kind::IdCard,
        Kind::Address,
        Kind::Postal,
        Kind::Agent,
    ];

    pub fn from_u8(v: u8) -> Kind {
        match v {
            0 => Kind::Name,
            1 => Kind::Phone,
            2 => Kind::IdCard,
            3 => Kind::Address,
            4 => Kind::Postal,
            _ => Kind::Agent,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Name => "name",
            Kind::Phone => "phone",
            Kind::IdCard => "idcard",
            Kind::Address => "address",
            Kind::Postal => "postal",
            Kind::Agent => "agent",
        }
    }

    pub fn from_str_opt(s: &str) -> Option<Kind> {
        match s {
            "name" | "姓名" => Some(Kind::Name),
            "phone" | "电话" | "手机" | "手机号" | "电话号" => Some(Kind::Phone),
            "idcard" | "id" | "身份证" | "身份证号" => Some(Kind::IdCard),
            "address" | "addr" | "地址" => Some(Kind::Address),
            "postal" | "邮编" => Some(Kind::Postal),
            "agent" | "经办人" => Some(Kind::Agent),
            _ => None,
        }
    }
}

/// 边标记位
pub const FLAG_FAMILY: u8 = 1; // 该关联涉及家庭成员字段
pub const FLAG_AGENT: u8 = 2; // 该关联涉及经办人字段（工作人员，弱关联）
pub const FLAG_ID_BAD: u8 = 4; // 身份证校验位不对（脏号，可能是导出时被截断/四舍五入）

/// 一条记录里抽出来的单个实体
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct Entity {
    pub kind: Kind,
    /// 归一化后的唯一键（去重、建索引都用它）
    pub key: String,
    /// 原始展示值（可选，落库时用 key 即可）
    pub raw: String,
    pub flags: u8,
}

impl Entity {
    pub fn new(kind: Kind, key: String, raw: String, flags: u8) -> Self {
        Entity { kind, key, raw, flags }
    }
}

/// 从一行/一条 INSERT 里解析出来的一条人员记录
#[derive(Clone, Debug, Default)]
#[allow(dead_code)]
pub struct RawRow {
    pub ents: Vec<Entity>,
    pub src: u32, // 来源文件编号，便于排障
    /// 该行在文件中的行号（1 起，0=未知）。预热回放的行也带得住行号，
    /// 否则 audit 会把一批记录全报成"最后一行"。
    pub line: u32,
}

#[allow(dead_code)]
impl RawRow {
    pub fn push(&mut self, e: Entity) {
        if !e.key.is_empty() {
            self.ents.push(e);
        }
    }
    pub fn is_empty(&self) -> bool {
        self.ents.len() < 2
    }
}
