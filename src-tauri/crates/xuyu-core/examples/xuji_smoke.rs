//! 絮语桌面接絮记冒烟：真实口语样本走 xuyu_core::memory（再导出 xuji-core）。
use xuyu_core::memory::{InMemoryStore, Memory};

fn main() {
    let mem = Memory::with_store(InMemoryStore::new());
    mem.record_for("lin", "user", "对了我生曰是1月3日别忘了啊");
    mem.record_for("lin", "user", "我朋友对芒果过敏，我自己是吃不了香菜，千万别给我放");
    mem.record_for("lin", "user", "我搬家了，现在住在江城市解放路12号");
    mem.record_for("lin", "user", "以前最喜欢粉色，现在改主意了，灰色才是我的菜");
    mem.record_for("su", "user", "我生日是9月9日，我住在海州市中山路88号");
    let ctx = mem.context_with_budgets_for("lin", "我生日哪天，住哪，不吃什么，喜欢什么颜色", 600, 200);
    let text = format!("{:?} {:?}", ctx.core_anchors, ctx.relevant_memories);
    println!("LIN注入: {text}");
    assert!(text.contains("1月3日"), "生日错别字应抽取");
    assert!(text.contains("解放路12号"), "完整地址应抽取");
    assert!(!text.contains("9月9日") && !text.contains("中山路"), "隔离泄漏");
    let ctx2 = mem.context_with_budgets_for("su", "我生日哪天住哪", 600, 200);
    let text2 = format!("{:?} {:?}", ctx2.core_anchors, ctx2.relevant_memories);
    println!("SU注入: {text2}");
    assert!(text2.contains("9月9日"));
    assert!(!text2.contains("1月3日"), "隔离泄漏2");
    println!("SMOKE OK");
}
