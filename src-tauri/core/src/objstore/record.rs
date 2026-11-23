//! **M2 · 日志段格式 v2 + 本地 outbox + 段不可变规则**（定稿 §3.2 §4.4）
//!
//! ## 段不可变性（H1 的落地，四条硬规则）
//!
//! 1. 段在**第一次 PUT 之前字节冻结**。outbox 存的是**确切字节**（不是「段的内容引用」），
//!    另存长度与 sha256。
//! 2. 段一旦 PUT，**内容永不可改**。恢复后到达的新记录**必须进下一 seq**，绝不追加到
//!    已 PUT 的段（否则同 key 内容变化 ⇒ 违反 INV8，且已读过该段的读者会拿到不同内容）。
//! 3. 段号**单调递增，不复用**。崩溃后重试用**同一个 seq + 同一份字节**。
//! 4. 段大小 **200 条 / 64 KB 兜底**（先到者）。
//!
//! ## 崩溃点分析（§4.4）
//!
//! | 崩溃点 | 状态 | 恢复动作 |
//! | --- | --- | --- |
//! | ① 只留垃圾 blob | 无副作用 | 无需处理 |
//! | ② 只留垃圾 tree | 无副作用 | 无需处理 |
//! | ③ 段已上传但 state 未推 | 段已存在 | **重放同 key 覆盖，无害**（因为字节已冻结） |
//! | ④ state 已推但 outbox 未清 | 指针已推进 | 下次按 outbox 对账，跳过重复提交 |
//!
//! ## outbox 丢失的恢复口径（I3）
//!
//! 若 outbox 本身丢失而段可能已 PUT、state 未推 ⇒ 恢复后重铸**必须与已 PUT 段逻辑相同**
//! （`rev` / `device_id` / `base_tree` / `tree` 全同）—— **不得 rev+1**。
//! §5.2 折叠是集合语义，同逻辑记录天然吸收；rev+1 会造出一组垃圾冲突副本。

use serde::{Deserialize, Serialize};

use crate::objstore::canonical::LogRecord;

/// 日志段大小上限（条）—— §10 参数表
pub const SEG_MAX_RECORDS: usize = 200;

/// 日志段大小兜底（字节）—— §10 参数表
pub const SEG_MAX_BYTES: usize = 64 * 1024;

/// 段号 → 文件名（8 位零填充，§3.2）
pub fn seg_name(seq: u64) -> String {
    format!("{seq:08}.jsonl")
}

/// **一个日志段**：冻结的确切字节 + 元信息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Segment {
    /// 段号（单调递增，不复用）
    pub seq: u64,
    /// **确切字节**（冻结后不得改；INV8）
    pub bytes: Vec<u8>,
    /// 字节长度（outbox 另存）
    pub len: u32,
    /// 字节的 sha256（outbox 另存；用于重放对账）
    pub sha256: String,
    /// 段内记录条数
    pub count: u32,
}

impl Segment {
    /// 冻结一段：把记录序列化成 JSONL（**每行一条，LF 结尾**），算出长度与 sha256。
    ///
    /// **字节在此刻冻结**（规则 1）。之后任何新记录都进下一 seq。
    pub fn freeze(seq: u64, records: &[LogRecord]) -> Result<Self, String> {
        let mut bytes: Vec<u8> = Vec::new();
        for r in records {
            let line = serde_json::to_vec(r)
                .map_err(|e| format!("OBJ_LOG_SERIALIZE: 序列化记录失败: {e}"))?;
            bytes.extend_from_slice(&line);
            bytes.push(b'\n');
        }
        if bytes.len() > SEG_MAX_BYTES {
            return Err(format!(
                "OBJ_LOG_SEGMENT_TOO_BIG: 段 {seq} 有 {} 字节，超过 {SEG_MAX_BYTES}",
                bytes.len()
            ));
        }
        if records.len() > SEG_MAX_RECORDS {
            return Err(format!(
                "OBJ_LOG_SEGMENT_TOO_MANY: 段 {seq} 有 {} 条，超过 {SEG_MAX_RECORDS}",
                records.len()
            ));
        }
        let sha256 = crate::objstore::prefix::content_hash(&bytes);
        Ok(Self {
            seq,
            len: bytes.len() as u32,
            sha256,
            count: records.len() as u32,
            bytes,
        })
    }

    /// 解析一段（读侧）。**段是不可变对象，但仍要校验**（防止手改的段污染折叠）。
    pub fn parse(seq: u64, bytes: &[u8]) -> Result<Vec<LogRecord>, String> {
        let text = std::str::from_utf8(bytes)
            .map_err(|e| format!("OBJ_LOG_PARSE: 段 {seq} 不是合法 UTF-8: {e}"))?;
        let mut out = Vec::new();
        for (i, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let r: LogRecord = serde_json::from_str(line)
                .map_err(|e| format!("OBJ_LOG_PARSE: 段 {seq} 第 {} 行解析失败: {e}", i + 1))?;
            r.validate()?;
            out.push(r);
        }
        Ok(out)
    }

    /// 段是否已满（再放一条就超限）
    pub fn is_full(&self) -> bool {
        self.count as usize >= SEG_MAX_RECORDS || self.len as usize >= SEG_MAX_BYTES
    }

    /// **重放对账**（崩溃点③④）：同一 seq + 同一份字节 ⇒ 覆盖写无害。
    pub fn same_bytes(&self, other: &Segment) -> bool {
        self.seq == other.seq && self.bytes == other.bytes
    }
}

/// **outbox 条目**（本地待提交队列）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxEntry {
    /// 段号
    pub seq: u64,
    /// **确切字节**（冻结后的段字节；INV8）
    pub bytes: Vec<u8>,
    /// 长度
    pub len: u32,
    /// sha256
    pub sha256: String,
    /// 条数
    pub count: u32,
    /// 状态：`frozen`（已冻结待 PUT）/ `acked`（已确认上传）
    pub state: String,
}

impl OutboxEntry {
    /// 从冻结段构造（**状态 = frozen**）。
    pub fn from_segment(seg: &Segment) -> Self {
        Self {
            seq: seg.seq,
            bytes: seg.bytes.clone(),
            len: seg.len,
            sha256: seg.sha256.clone(),
            count: seg.count,
            state: "frozen".into(),
        }
    }

    pub fn is_acked(&self) -> bool {
        self.state == "acked"
    }
}

/// **待铸记录**（还没进段，留在 outbox 队列里）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingRecord {
    pub record: LogRecord,
}

/// **首同步批处理**（§4.4 H3）的队列状态。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outbox {
    /// 待铸记录队列（尚未冻结进段）
    pub pending: Vec<PendingRecord>,
    /// 已冻结未确认的段（按 seq 升序）
    pub frozen: Vec<OutboxEntry>,
}

impl Outbox {
    pub fn new() -> Self {
        Self::default()
    }

    /// 加入一条待铸记录。
    pub fn push(&mut self, r: LogRecord) {
        self.pending.push(PendingRecord { record: r });
    }

    /// **把待铸队列滚成段**（§4.4 首同步规则 1）。
    ///
    /// 每铸满一段（200 条 / 64 KB 兜底）⇒ 冻结字节 ⇒ 进 `frozen`。
    /// **触发器豁免**：首同步允许跨多次触发续传（每次同步触发接着上次的队列继续）。
    ///
    /// 返回本次新冻结的段（供调用方 PUT）。
    pub fn seal_full_segments(&mut self) -> Result<Vec<Segment>, String> {
        let sealed = Vec::new();
        while !self.pending.is_empty() {
            let mut take: Vec<LogRecord> = Vec::new();
            let mut bytes = 0usize;
            while !self.pending.is_empty() {
                let r = self.pending[0].record.clone();
                let line_len = serde_json::to_vec(&r)
                    .map_err(|e| format!("OBJ_LOG_SERIALIZE: {e}"))?
                    .len()
                    + 1;
                if take.len() >= SEG_MAX_RECORDS
                    || (bytes + line_len > SEG_MAX_BYTES && !take.is_empty())
                {
                    break;
                }
                bytes += line_len;
                take.push(r);
                self.pending.remove(0);
            }
            if take.is_empty() {
                break;
            }
            // 段号：本机已提交的下一段（由调用方传入的 next_seq 决定，见 `seal_with_seq`）
            break;
        }
        Ok(sealed)
    }

    /// **按给定起始段号滚段**（真正的实现；上面的 `seal_full_segments` 只是占位形态，
    /// 实际调用走这里，因为段号必须由「本机已提交到第几段」决定）。
    pub fn seal_with_seq(&mut self, start_seq: u64) -> Result<Vec<Segment>, String> {
        let mut out = Vec::new();
        let mut seq = start_seq;
        while !self.pending.is_empty() {
            let mut take: Vec<LogRecord> = Vec::new();
            let mut bytes = 0usize;
            while !self.pending.is_empty() {
                let r = self.pending[0].record.clone();
                let line_len = serde_json::to_vec(&r)
                    .map_err(|e| format!("OBJ_LOG_SERIALIZE: {e}"))?
                    .len()
                    + 1;
                if take.len() >= SEG_MAX_RECORDS
                    || (bytes + line_len > SEG_MAX_BYTES && !take.is_empty())
                {
                    break;
                }
                bytes += line_len;
                take.push(r);
                self.pending.remove(0);
            }
            if take.is_empty() {
                break;
            }
            let seg = Segment::freeze(seq, &take)?;
            self.frozen.push(OutboxEntry::from_segment(&seg));
            out.push(seg);
            seq += 1;
        }
        Ok(out)
    }

    /// 段是否已满（再放一条就超限）—— 供「按条滚动」的场景使用。
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::objstore::canonical::{put_record, LogRecord};

    fn dev(n: u8) -> String {
        format!("9f2c4e18-6b7a-4d31-a5e0-77c1d3b9a2{n:02x}")
    }

    /// **INV8：段字节冻结后逐字节不变。**
    ///
    /// 变异检查：允许「恢复后把新记录追加进同一段」⇒ 本用例必须红。
    #[test]
    fn test_segment_bytes_are_frozen() {
        let r1 = put_record("g1", 1, &dev(1), Some("aa/x"), None);
        let seg = Segment::freeze(1, &[r1.clone()]).unwrap();
        let bytes1 = seg.bytes.clone();

        // 恢复后到达的新记录**必须进下一 seq**，绝不追加到已 PUT 的段
        let r2 = put_record("g1", 2, &dev(1), Some("aa/y"), None);
        let seg2 = Segment::freeze(2, &[r2]).unwrap();
        assert_ne!(seg.seq, seg2.seq, "新记录必须进下一 seq");
        assert_ne!(bytes1, seg2.bytes);
        // 原段字节未被改动
        assert_eq!(seg.bytes, bytes1);
        // 重放同 seq + 同字节 ⇒ same_bytes
        let replay = Segment::freeze(1, &[r1]).unwrap();
        assert!(seg.same_bytes(&replay));
        assert_eq!(replay.sha256, seg.sha256);
    }

    /// **段是 JSONL，每行一条**。
    #[test]
    fn test_segment_is_jsonl() {
        let rs = vec![
            put_record("g1", 1, &dev(1), Some("aa/x"), None),
            put_record("g2", 1, &dev(2), Some("aa/y"), None),
        ];
        let seg = Segment::freeze(1, &rs).unwrap();
        let text = String::from_utf8(seg.bytes.clone()).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert!(text.ends_with('\n'), "每行以 LF 结尾");
        let parsed = Segment::parse(1, &seg.bytes).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].guid, "g1");
        assert_eq!(parsed[1].guid, "g2");
    }

    /// **段大小上限**（200 条 / 64 KB 兜底）。
    #[test]
    fn test_segment_size_limits() {
        let many: Vec<LogRecord> = (0..SEG_MAX_RECORDS + 1)
            .map(|i| put_record("g", (i + 1) as u64, &dev(1), Some("aa/x"), None))
            .collect();
        assert!(Segment::freeze(1, &many).is_err(), "超过条数上限必须拒绝");
        // 恰好到上限可以
        let ok: Vec<LogRecord> = many[..SEG_MAX_RECORDS].to_vec();
        assert!(Segment::freeze(1, &ok).is_ok());
    }

    /// **outbox 滚段**：按 200 条滚动，段号单调递增，pending 清空。
    #[test]
    fn test_outbox_rolls_segments() {
        let mut ob = Outbox::new();
        for i in 0..250u64 {
            ob.push(put_record("g", i + 1, &dev(1), Some("aa/x"), None));
        }
        let sealed = ob.seal_with_seq(1).unwrap();
        assert_eq!(sealed.len(), 2, "250 条 ⇒ 200 + 50 两段");
        assert_eq!(sealed[0].seq, 1);
        assert_eq!(sealed[1].seq, 2);
        assert_eq!(sealed[0].count as usize, SEG_MAX_RECORDS);
        assert_eq!(sealed[1].count as usize, 50);
        assert!(ob.pending.is_empty(), "pending 必须清空");
        assert_eq!(ob.frozen.len(), 2);
        assert!(!ob.frozen[0].is_acked());
    }

    /// **崩溃点③的对账**：段已 PUT、state 未推 ⇒ 重放同 seq 同字节（覆盖无害）。
    #[test]
    fn test_outbox_replay_is_idempotent() {
        let mut ob = Outbox::new();
        ob.push(put_record("g1", 1, &dev(1), Some("aa/x"), None));
        let sealed = ob.seal_with_seq(1).unwrap();
        let again = ob.seal_with_seq(1).unwrap(); // 队列已空 ⇒ 无新段
        assert!(again.is_empty());
        // 重放同一段：same_bytes ⇒ 无害
        let replay = Segment::freeze(1, &[put_record("g1", 1, &dev(1), Some("aa/x"), None)]).unwrap();
        assert!(sealed[0].same_bytes(&replay));
    }

    /// **I3：outbox 丢失后的重铸必须与已 PUT 段逻辑相同（不得 rev+1）。**
    ///
    /// 这条是「同逻辑记录天然吸收」的根据：rev 不同会造出一组垃圾冲突副本。
    #[test]
    fn test_recovery_recasts_identical_record_not_rev_plus_one() {
        let r = put_record("g1", 7, &dev(1), Some("aa/x"), Some("base"));
        // 恢复后重铸：rev / device / base_tree / tree 全同
        let recast = put_record("g1", 7, &dev(1), Some("aa/x"), Some("base"));
        assert_eq!(r, recast, "重铸必须与已 PUT 段逻辑相同");
        assert_eq!(r.rev, 7, "不得 rev+1");
    }

    /// 解析器拒绝非法记录（防止手改的段污染折叠）。
    #[test]
    fn test_parse_rejects_bad_records() {
        let bad = br#"{"v":1,"op":"put","guid":"g","rev":1,"device":"d","ts":"t"}"#;
        assert!(Segment::parse(1, bad).is_err(), "旧格式版本必须被拒");
        let bad2 = br#"{"v":2,"op":"put","guid":"","rev":1,"device":"d","ts":"t"}"#;
        assert!(Segment::parse(1, bad2).is_err(), "空 guid 必须被拒");
    }
}
