//! ツールの一覧(`config/tools.json`)と、この端末。元: `portal/catalog.py` `portal/identity.py`

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value as J};

use crate::home;
use crate::pyjson::{py_str, text_or_empty};
use crate::pyjson_read::{decode, loads, without_bom};
use crate::pynum::{is_space, strip};
use crate::pystr;
use crate::remote_stop::Env;

#[derive(Debug, Clone)]
pub struct Tool {
    pub id: String,
    pub title: String,
    pub name: String,
    pub dir: PathBuf,
    pub scheme: String,
    env_prefix: String,
    local_dir_name: String,
    aliases: Vec<String>,
}

/// 比べるときの形(空白は全部落とす)
pub fn fold(text: &str) -> String {
    pystr::casefold(&pystr::nfkc(text)).chars().filter(|c| !is_space(*c)).collect()
}

fn read(path: &Path) -> Map<String, J> {
    match std::fs::read(path).ok().and_then(|b| loads(without_bom(decode(&b).ok()?)).ok()) {
        Some(J::Object(o)) => o,
        _ => Map::new(),
    }
}

impl Tool {
    fn new(raw: &J, root: &Path) -> Self {
        let or = |keys: &[&str], other: String| keys.iter().map(|k| text_or_empty(&raw[*k])).find(|t| !t.is_empty()).unwrap_or(other);
        let id = py_str(&raw["id"]);
        let rel = or(&["dir"], ".".into());
        Self {
            title: or(&["title"], id.clone()), name: or(&["name", "title"], id.clone()), scheme: or(&["scheme"], id.clone()),
            env_prefix: or(&["env_prefix"], id.to_uppercase()), local_dir_name: or(&["local_dir_name", "env_prefix"], id.clone()),
            aliases: raw["aliases"].as_array().into_iter().flatten().map(text_or_empty).filter(|a| !a.is_empty()).collect(),
            dir: if rel == "." { root.into() } else { root.join(rel).components().collect() }, id,
        }
    }

    fn config(&self, key: &str) -> String {
        read(&self.dir.join("config").join("app.json")).get(key).map_or_else(String::new, py_str)
    }

    pub fn version(&self) -> String {
        self.config("version")
    }

    /// このツールの手元の領域
    pub fn local_root(&self, env: &Env) -> PathBuf {
        let at = |name: &str| Some(strip(&env(name).unwrap_or_default()).to_string()).filter(|t| !t.is_empty());
        if let Some(own) = at(&format!("{}_LOCAL_DIR", self.env_prefix)) {
            return crate::pyos::plain(&own);
        }
        let name = Some(self.config("local_dir_name")).filter(|n| !n.is_empty()).unwrap_or_else(|| self.local_dir_name.clone());
        match at("LOCALAPPDATA") {
            Some(base) => home::under(Path::new(&base), &name),
            None => at("XDG_DATA_HOME").map_or_else(|| PathBuf::from(at("HOME").unwrap_or_default()).join(".local").join("share"), PathBuf::from).join(name),
        }
    }

    pub fn words(&self) -> Vec<String> {
        [&self.id, &self.title, &self.name].into_iter().chain(&self.aliases).filter(|w| !w.is_empty()).map(|w| fold(w)).collect()
    }

    pub fn to_json(&self) -> J {
        json!({"id": self.id, "title": self.title, "name": self.name, "version": self.version()})
    }
}

pub struct Catalog {
    pub portal: Tool,
    pub tools: Vec<Tool>,
}

impl Catalog {
    pub fn load(root: &Path) -> Self {
        let raw = J::Object(read(&root.join("config").join("tools.json")));
        Self { portal: Tool::new(&raw["portal"], root), tools: raw["tools"].as_array().into_iter().flatten().map(|t| Tool::new(t, root)).collect() }
    }

    pub fn by_id(&self, id: &str) -> Option<&Tool> {
        self.tools.iter().find(|t| t.id == id)
    }

    pub fn ids(&self) -> Vec<String> {
        self.tools.iter().map(|t| t.id.clone()).collect()
    }

    /// 人が書いた名前(題・呼び名・別の名前)から
    pub fn find(&self, word: &str) -> Option<&Tool> {
        let key = fold(word);
        self.tools.iter().find(|t| !key.is_empty() && t.words().contains(&key))
    }

    /// 4ツールと入口
    pub fn all(&self) -> impl Iterator<Item = &Tool> {
        self.tools.iter().chain([&self.portal])
    }
}

/// いまの利用者と PC
#[derive(Debug, Clone)]
pub struct Me {
    pub login: String,
    pub pc: String,
}

impl Me {
    pub fn label(&self) -> String {
        let or = |t: &str| if t.is_empty() { "(不明)".to_string() } else { t.into() };
        format!("{} @ {}", or(&self.login), or(&self.pc))
    }

    pub fn to_json(&self) -> J {
        json!({"login_id": self.login, "pc_name": self.pc, "label": self.label()})
    }
}
