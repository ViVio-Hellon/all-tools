//! いま動いている、途中で止めたくない仕事の名前(元: `running.py`)

use std::collections::BTreeMap;
use std::sync::Mutex;

#[derive(Default)]
pub struct Running(Mutex<BTreeMap<String, usize>>);

/// 持っているあいだ、その仕事が動いている
pub struct Busy<'a>(&'a Running, String);

impl Running {
    fn all(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, usize>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn begin(&self, label: &str) -> Busy<'_> {
        *self.all().entry(label.into()).or_default() += 1;
        Busy(self, label.into())
    }
    pub fn labels(&self) -> Vec<String> {
        self.all().keys().cloned().collect()
    }
}

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        let mut all = self.0.all();
        if let Some(n) = all.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                all.remove(&self.1);
            }
        }
    }
}
