//! **文件树 / tree 对象 / 路径安全**（定稿 §3.3；M1 的载体）
//!
//! ## tree 对象
//!
//! ```json
//! {"v":1,"files":[{"p":"note.md","h":"ab/ab12…","s":4812}]}
//! ```
//!
//! - `p` 是**笔记内相对路径**，必须满足：不以 `/` 开头、不含 `..`、不含盘符与 `\`，长度受限。
//!   **读写两侧都要校验**（这是唯一的路径穿越入口）。
//! - **写入前必须 NFC 归一**（读侧同一函数），否则同一逻辑文件在 macOS（NFD）与
//!   Windows/Linux（NFC）端会生成不同的 `p` ⇒ `preserve` 把它当两个路径 ⇒ 假冲突副本 +
//!   tree 分歧（S4）。
//!
//! ## 附件就在 tree 里
//!
//! 附件不是独立实体，是这篇 tree 下的一个文件 ⇒ 不需要 `op:att`、不需要独立附件命名空间；
//! 一篇笔记的附件与正文共享**同一个 rev**。
//!
//! ## 字节规范（INV21 的同源要求）
//!
//! tree 的 key 是**内容 hash** ⇒ 同一棵树在两台设备上必须产出**逐字节相同**的 JSON，
//! 否则会得到两个不同 key 的 tree 对象。本模块因此**手写规范序列化**（不依赖 serde_json 的
//! 字段顺序）：字段名一律 ASCII 升序、`files[]` 按路径升序、无空白、无尾随空白、LF。
//!
//! 快照（[`crate::objstore::snapshot`]）用同一套规范。

use crate::objstore::prefix::content_hash;

/// tree 格式版本
pub const TREE_VERSION: u32 = 1;

/// **空树的约定常量**（定稿 §5.3 S5）。
///
/// `hash(∅)` = 空树约定常量（固定 64 位十六进制字面量，实现里写死；首铸时胜者
/// `base_tree` 与之一致）。**两个常量任选，关键是唯一** —— 否则两个实现者写出不同的
/// 折叠结果（违反 §5.2 的顺序无关 / 幂等）。
///
/// 值 = `sha256("{\"files\":[],\"v\":1}")`（规范序列化下的空树）。
pub const EMPTY_TREE_HASH: &str = "562da8d95194e15d544abefaf29db5a4873fde5b51474c70d61f070697f130c7";

/// **Deleted 状态的哨兵常量**（定稿 §5.3 S5）。
///
/// `hash(Deleted)` = 哨兵常量（≠ 任何树 hash；复活场景下漂移分支恒触发 —— 而 `preserve`
/// 对无文件的 state 是 no-op，无害）。
pub const DELETED_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// 路径穿越错误码
pub const ERR_PATH_UNSAFE: &str = "OBJ_PATH_UNSAFE";

/// 相对路径最大长度（字节）
pub const MAX_REL_PATH_LEN: usize = 512;

/// tree 里的一个文件（§3.3）
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TreeFile {
    /// 笔记内相对路径（**NFC 归一**、`/` 分隔）
    pub p: String,
    /// blob 对象 id（`{hh}/{hash}`）
    pub h: String,
    /// 字节数
    pub s: u64,
}

impl TreeFile {
    pub fn new(p: &str, h: &str, s: u64) -> Self {
        Self {
            p: p.to_string(),
            h: h.to_string(),
            s,
        }
    }
}

/// 一篇笔记的**文件树**（§3.3）
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Tree {
    #[serde(default = "tree_version_default")]
    pub v: u32,
    #[serde(default)]
    pub files: Vec<TreeFile>,
}

fn tree_version_default() -> u32 {
    TREE_VERSION
}

impl Tree {
    pub fn new(mut files: Vec<TreeFile>) -> Self {
        files.sort_by(|a, b| a.p.as_bytes().cmp(b.p.as_bytes()));
        Self {
            v: TREE_VERSION,
            files,
        }
    }

    pub fn empty() -> Self {
        Self {
            v: TREE_VERSION,
            files: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// 按路径找文件
    pub fn get(&self, p: &str) -> Option<&TreeFile> {
        self.files.iter().find(|f| f.p == p)
    }

    /// 插入或替换一个路径（**保持按路径升序** ⇒ 规范序列化稳定）。
    pub fn upsert(&mut self, f: TreeFile) {
        match self.files.binary_search_by(|x| x.p.as_bytes().cmp(f.p.as_bytes())) {
            Ok(i) => self.files[i] = f,
            Err(i) => self.files.insert(i, f),
        }
    }

    /// 删一个路径
    pub fn remove(&mut self, p: &str) -> bool {
        let before = self.files.len();
        self.files.retain(|f| f.p != p);
        self.files.len() != before
    }

    /// 该路径是否已被占用（冲突副本命名时判定 `#n` 用）
    pub fn has_path(&self, p: &str) -> bool {
        self.get(p).is_some()
    }

    /// **规范序列化字节**（INV21 同源：字段名 ASCII 升序、files 按路径升序、无空白）。
    ///
    /// `{"files":[{"h":"…","p":"…","s":N},…],"v":1}`
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let mut out = String::with_capacity(64 + self.files.len() * 96);
        out.push_str("{\"files\":[");
        let mut first = true;
        let mut files = self.files.clone();
        files.sort_by(|a, b| a.p.as_bytes().cmp(b.p.as_bytes()));
        for f in &files {
            if !first {
                out.push(',');
            }
            first = false;
            out.push_str("{\"h\":");
            push_json_string(&mut out, &f.h);
            out.push_str(",\"p\":");
            push_json_string(&mut out, &f.p);
            out.push_str(",\"s\":");
            out.push_str(&f.s.to_string());
            out.push('}');
        }
        out.push_str("],\"v\":");
        out.push_str(&self.v.to_string());
        out.push('}');
        out.into_bytes()
    }

    /// **tree 的内容 hash**（sha256 十六进制）—— tree key = 该 hash 的 `{hh}/{hash}` 形态。
    pub fn hash(&self) -> String {
        content_hash(&self.canonical_bytes())
    }

    /// tree 的**对象 id**（`{hh}/{hash}`）—— 日志记录与快照里存的就是它。
    pub fn id(&self) -> String {
        crate::objstore::prefix::content_id(&self.hash())
    }

    /// 解析 tree JSON（读侧：不做规范排序，只保证语义正确）。
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        let t: Tree = serde_json::from_slice(bytes)
            .map_err(|e| format!("OBJ_TREE_PARSE: 解析 tree 失败: {e}"))?;
        if t.v != TREE_VERSION {
            return Err(format!("OBJ_TREE_PARSE: 不支持的 tree 版本 {}", t.v));
        }
        for f in &t.files {
            validate_rel_path(&f.p)?;
        }
        Ok(t)
    }

    /// **该路径是否已是冲突副本名**（含 `(conflict ` 标记）。
    ///
    /// 定稿 §5.3 B2 / §7.4：已是冲突名的路径**不再二次改名**，杜绝
    /// `note (conflict B) (conflict base).md` 式嵌套。
    pub fn is_conflict_path(p: &str) -> bool {
        p.contains("(conflict ")
    }
}

/// JSON 字符串转义（最小集：引号 / 反斜杠 / 控制字符）
pub fn push_json_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// **NFC 归一**（S4）。写入前必须调用；读侧同一函数。
pub fn nfc(s: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    s.nfc().collect()
}

/// **标签归一**：空集合 ≡ `None`（清单 `note_tag` 无行 ≡ 云端记录无 `tags`）。
///
/// 所有比较/落盘都必须过它 —— 否则 `Some([])` 与 `None` 会被判成"不同" ⇒
/// 本地与云端语义一致却永远判脏，每轮同步多铸一版。
pub fn norm_tags(t: &Option<Vec<String>>) -> Option<Vec<String>> {
    let v = t.as_ref()?;
    let cleaned: Vec<String> = v
        .iter()
        .map(|s| nfc(s.trim()))
        .filter(|s| !s.is_empty())
        .collect();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

/// **标签集合比较**（顺序无关、空 ≡ None）。
///
/// 顺序无关是必须的：标签是集合语义，两端追加顺序天然不同（云端记录里的顺序取决于
/// 谁最后写），按向量顺序比会让"内容相同的两组标签"永远判脏。
pub fn tags_eq(a: &Option<Vec<String>>, b: &Option<Vec<String>>) -> bool {
    let norm = |t: &Option<Vec<String>>| -> Vec<String> {
        let mut v = norm_tags(t).unwrap_or_default();
        v.sort();
        v.dedup();
        v
    };
    norm(a) == norm(b)
}

/// **路径安全校验**（§3.3：这是唯一的路径穿越入口，**读写两侧都要校验**）。
///
/// 拒绝：以 `/` 开头、含 `..` 段、含 `\`、含盘符（`C:`）、空段、超长。
pub fn validate_rel_path(p: &str) -> Result<(), String> {
    if p.is_empty() {
        return Err(format!("{ERR_PATH_UNSAFE}: 路径为空"));
    }
    if p.len() > MAX_REL_PATH_LEN {
        return Err(format!(
            "{ERR_PATH_UNSAFE}: 路径过长（{} > {MAX_REL_PATH_LEN}）",
            p.len()
        ));
    }
    if p.starts_with('/') {
        return Err(format!("{ERR_PATH_UNSAFE}: 路径不得以 / 开头：{p}"));
    }
    if p.contains('\\') {
        return Err(format!("{ERR_PATH_UNSAFE}: 路径不得含反斜杠：{p}"));
    }
    // 盘符：`C:` / `c:` 形态（冒号本身在 POSIX 合法，但盘符会逃出目录语义）
    let bytes = p.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return Err(format!("{ERR_PATH_UNSAFE}: 路径不得含盘符：{p}"));
    }
    for seg in p.split('/') {
        if seg.is_empty() {
            return Err(format!("{ERR_PATH_UNSAFE}: 路径含空段：{p}"));
        }
        if seg == ".." {
            return Err(format!("{ERR_PATH_UNSAFE}: 路径不得含 .. 段：{p}"));
        }
        if seg == "." {
            return Err(format!("{ERR_PATH_UNSAFE}: 路径不得含 . 段：{p}"));
        }
    }
    Ok(())
}

/// **冲突副本名**（定稿 §5.7，确定性命名）。
///
/// | 原路径 | 冲突副本名 |
/// | --- | --- |
/// | `note.md` | `note (conflict {id}).md` |
/// | `index_files/img-1.png` | `index_files/img-1 (conflict {id}).png` |
/// | 其它 `a/b.txt` | `a/b (conflict {id}).txt` |
///
/// `{id}` = 候选的 `device_id` **短形式**（前 8 位十六进制）；基线漂移用固定字面量 `base`。
///
/// **不用计数器**（`note (conflict).md` / `note (conflict 2).md`）：计数器依赖「这是第几个冲突」，
/// 而两侧各自的计数可能不同 ⇒ 又一次分歧。设备 id 是**事实**，不是**计数**（INV15）。
///
/// `n > 0` 时追加 `#{n}`（放在扩展名之前 ⇒ 副本仍是合法文件名）。
pub fn conflict_name(path: &str, id: &str, n: u32) -> String {
    let (dir, file) = match path.rfind('/') {
        Some(i) => (&path[..=i], &path[i + 1..]),
        None => ("", path),
    };
    // 扩展名 = 文件名里最后一个 '.'（且不在首位）
    let (stem, ext) = match file.rfind('.') {
        Some(i) if i > 0 => (&file[..i], &file[i..]),
        _ => (file, ""),
    };
    // B2：源路径**本身已是冲突副本名** ⇒ **不再二次改名**，只追加 `#{n}`
    // （杜绝 `note (conflict B) (conflict base).md` 式嵌套）
    let mut name = if Tree::is_conflict_path(path) {
        stem.to_string()
    } else {
        // §10：id 用**前 8 位十六进制**的短形式（`base` 等字面量原样保留）
        format!("{stem} (conflict {})", crate::objstore::prefix::conflict_id(id))
    };
    if n > 0 {
        name.push_str(&format!("#{n}"));
    }
    name.push_str(ext);
    format!("{dir}{name}")
}

/// **在 tree 里找一个未被占用的冲突副本名**（§5.7：「若目标名已被占用 ⇒ 追加 `#{n}`，
/// `n` 取**最小的未被占用整数**（从 1 开始）。所有设备用同一份 `T` 与同一组候选 ⇒
/// 占用集相同 ⇒ 选出的 `n` 相同」）。
pub fn free_conflict_name(tree: &Tree, path: &str, id: &str) -> String {
    let base = conflict_name(path, id, 0);
    if !tree.has_path(&base) {
        return base;
    }
    let mut n = 1u32;
    loop {
        let cand = conflict_name(path, id, n);
        if !tree.has_path(&cand) {
            return cand;
        }
        n += 1;
        if n > 4096 {
            // 理论上不可达（tree 文件数有界）；真到这步就退到带 hash 的名字，绝不覆盖
            return format!("{base}#{}", &content_hash(path.as_bytes())[..8]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_empty_tree_hash_constant_matches_canonical_bytes() {
        // **S5：常量必须是「唯一」的** ⇒ 用实现自算的规范字节验一次。
        let t = Tree::empty();
        assert_eq!(t.canonical_bytes(), br#"{"files":[],"v":1}"#.to_vec());
        assert_eq!(t.hash(), EMPTY_TREE_HASH);
        // 任何非空树都不可能等于空树常量（否则 `hash(∅)` 与真树撞了）
        let t2 = Tree::new(vec![TreeFile::new("note.md", "aa/bb", 1)]);
        assert_ne!(t2.hash(), EMPTY_TREE_HASH);
        // Deleted 哨兵 ≠ 空树常量，也 ≠ 任何树 hash
        assert_ne!(DELETED_HASH, EMPTY_TREE_HASH);
    }

    /// **S4：NFC 归一** —— NFD 文件名入库 ⇒ tree 里 `p` 必须是 NFC 形式。
    #[test]
    fn test_nfc_normalization_is_applied() {
        // "é" 的 NFD 形态（e + U+0301）与 NFC 形态（U+00E9）
        let nfd = "cafe\u{0301}.md";
        let nfc_form = "caf\u{00e9}.md";
        assert_ne!(nfd, nfc_form);
        assert_eq!(nfc(nfd), nfc_form);
        // 读侧同一函数 ⇒ 两端算出同一个 p
        assert_eq!(nfc(nfd), nfc(nfc_form));
    }

    #[test]
    fn test_path_safety_rejects_traversal() {
        for bad in [
            "/etc/passwd",
            "../outside",
            "a/../../b",
            "a\\b",
            "C:/win",
            "c:x",
            "",
            "a//b",
            "./x",
        ] {
            assert!(
                validate_rel_path(bad).is_err(),
                "必须拒绝路径穿越：{bad}"
            );
        }
        for ok in ["note.md", "index_files/img-1.png", "a/b/c.txt"] {
            assert!(validate_rel_path(ok).is_ok(), "应通过：{ok}");
        }
    }

    /// **§5.7 冲突副本命名**：带 `device_id` 短形式，**不带计数器**。
    #[test]
    fn test_conflict_naming_is_device_based() {
        assert_eq!(
            conflict_name("note.md", "b71d4e02", 0),
            "note (conflict b71d4e02).md"
        );
        assert_eq!(
            conflict_name("index_files/img-1.png", "b71d4e02", 0),
            "index_files/img-1 (conflict b71d4e02).png"
        );
        assert_eq!(
            conflict_name("a/b.txt", "b71d4e02", 0),
            "a/b (conflict b71d4e02).txt"
        );
        // 基线漂移用固定字面量
        assert_eq!(
            conflict_name("note.md", "base", 0),
            "note (conflict base).md"
        );
        // 占用时追加 #n（最小未占用）
        let mut t = Tree::empty();
        t.upsert(TreeFile::new("note (conflict d1).md", "aa/x", 1));
        assert_eq!(free_conflict_name(&t, "note.md", "d1"), "note (conflict d1)#1.md");
        t.upsert(TreeFile::new("note (conflict d1)#1.md", "aa/y", 1));
        assert_eq!(free_conflict_name(&t, "note.md", "d1"), "note (conflict d1)#2.md");
    }

    /// **INV21 同源**：同一棵树在两台设备上必须产出逐字节相同的 JSON。
    #[test]
    fn test_canonical_bytes_are_order_independent() {
        let a = Tree::new(vec![
            TreeFile::new("note.md", "aa/1", 10),
            TreeFile::new("index_files/i.png", "bb/2", 20),
        ]);
        let b = Tree::new(vec![
            TreeFile::new("index_files/i.png", "bb/2", 20),
            TreeFile::new("note.md", "aa/1", 10),
        ]);
        assert_eq!(a.canonical_bytes(), b.canonical_bytes());
        assert_eq!(a.hash(), b.hash());
        // 字段名 ASCII 升序（files 在 v 前；h/p/s 升序）
        let s = String::from_utf8(a.canonical_bytes()).unwrap();
        assert!(s.starts_with("{\"files\":[{\"h\":"), "{s}");
        assert!(s.ends_with("\"v\":1}"), "{s}");
    }

    /// 特殊字符路径必须正确转义（否则两台设备字节不同 ⇒ 不同 tree hash）。
    #[test]
    fn test_canonical_bytes_escape_special_chars() {
        // ⚠️ 反斜杠在路径里**非法**（§3.3 路径安全）⇒ 这里用「引号 + 中文」做转义用例
        let t = Tree::new(vec![TreeFile::new("a\"b中c.md", "aa/1", 1)]);
        let s = String::from_utf8(t.canonical_bytes()).unwrap();
        assert!(s.contains("a\\\"b中c.md"), "{s}");
        // 往返解析
        let back = Tree::parse(&t.canonical_bytes()).unwrap();
        assert_eq!(back.files[0].p, "a\"b中c.md");
    }
}
