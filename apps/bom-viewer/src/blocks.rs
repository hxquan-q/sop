//! 搭积木：按 STEP 摘要保存的命名模块，每块是一组已选安装位置。

use serde_json::{json, Value};
use std::path::{Path, PathBuf};

const VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Block {
    pub id: String,
    pub name: String,
    pub paths: Vec<String>,
}

#[derive(Default, Clone, Debug)]
pub(crate) struct BlockBook {
    pub blocks: Vec<Block>,
    next: u64,
}

pub(crate) fn dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("BomDesktop").join("modules")
}

fn file(dir: &Path, step: &str) -> PathBuf {
    dir.join(format!("{step}.json"))
}

impl BlockBook {
    /// 同一步骤的文件缺失或损坏时返回空表，不阻断打开图纸。
    pub(crate) fn load(dir: &Path, step: &str) -> Self {
        let Ok(bytes) = std::fs::read(file(dir, step)) else { return Self::default() };
        let Ok(value) = serde_json::from_slice::<Value>(&bytes) else { return Self::default() };
        let mut book = Self::default();
        for item in value.get("blocks").and_then(Value::as_array).into_iter().flatten() {
            let (Some(id), Some(name)) = (item.get("id").and_then(Value::as_str), item.get("name").and_then(Value::as_str)) else { continue };
            let paths: Vec<String> = item
                .get("paths")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            if paths.is_empty() || book.blocks.iter().any(|block| block.id == id) {
                continue;
            }
            if let Some(number) = id.strip_prefix('b').and_then(|n| n.parse::<u64>().ok()) {
                book.next = book.next.max(number + 1);
            }
            book.blocks.push(Block { id: id.to_owned(), name: name.to_owned(), paths });
        }
        book.next = book.next.max(value.get("next").and_then(Value::as_u64).unwrap_or(0));
        book
    }

    pub(crate) fn save(&self, dir: &Path, step: &str) -> Result<(), String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("模块目录创建失败：{e}"))?;
        let blocks: Vec<Value> = self.blocks.iter().map(|block| json!({ "id": block.id, "name": block.name, "paths": block.paths })).collect();
        let bytes = serde_json::to_vec_pretty(&json!({ "version": VERSION, "stepSha256": step, "next": self.next, "blocks": blocks }))
            .map_err(|e| e.to_string())?;
        solidcraft_engine::io::safe_write::write_atomic_no_follow(&file(dir, step), &bytes).map_err(|e| format!("模块保存失败：{e}"))
    }

    pub(crate) fn add(&mut self, paths: Vec<String>) -> usize {
        let mut number = 1;
        let name = loop {
            let candidate = format!("模块 {number:02}");
            if !self.blocks.iter().any(|block| block.name == candidate) {
                break candidate;
            }
            number += 1;
        };
        let id = format!("b{}", self.next);
        self.next += 1;
        self.blocks.push(Block { id, name, paths });
        self.blocks.len() - 1
    }

    pub(crate) fn rename(&mut self, index: usize, name: &str) -> bool {
        let name = name.trim();
        let Some(block) = self.blocks.get_mut(index) else { return false };
        if name.is_empty() || block.name == name {
            return false;
        }
        block.name = name.to_owned();
        true
    }

    pub(crate) fn remove(&mut self, index: usize) -> bool {
        if index < self.blocks.len() {
            self.blocks.remove(index);
            true
        } else {
            false
        }
    }

    pub(crate) fn shift(&mut self, index: usize, delta: isize) -> bool {
        let Some(to) = index.checked_add_signed(delta) else { return false };
        if index >= self.blocks.len() || to >= self.blocks.len() {
            return false;
        }
        self.blocks.swap(index, to);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_round_trip_through_the_step_file() {
        let scratch = std::env::temp_dir().join(format!("bom-blocks-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&scratch);
        let mut book = BlockBook::default();
        assert_eq!(book.add(vec!["1/2".into(), "1/3".into()]), 0);
        assert_eq!(book.add(vec!["1/4".into()]), 1);
        assert_eq!(book.blocks[1].name, "模块 02");
        assert!(book.rename(1, " 底座 "));
        assert_eq!(book.blocks[1].name, "底座");
        assert!(!book.rename(1, "   "));
        assert!(book.shift(1, -1));
        assert_eq!(book.blocks[0].name, "底座");
        assert!(!book.shift(0, -1));
        assert!(!book.shift(1, 1));
        book.save(&scratch, "abc").unwrap();
        let loaded = BlockBook::load(&scratch, "abc");
        assert_eq!(loaded.blocks, book.blocks);
        let mut loaded = loaded;
        let index = loaded.add(vec!["9".into()]);
        assert_eq!(loaded.blocks[index].id, "b2", "new ids must not reuse saved ones");
        assert_eq!(loaded.blocks[index].name, "模块 02");
        assert!(loaded.remove(0));
        assert!(!loaded.remove(9));
        assert!(BlockBook::load(&scratch, "missing").blocks.is_empty());
        let _ = std::fs::remove_dir_all(&scratch);
    }
}
