/// 并发测试的出口打散重排
/// 作者: TanXiang
///
/// 批量测速/探测按列表顺序切并发块时，同一机场同一地区的节点往往连续排列且
/// 共用同一台中转机（订阅里的 `server` 相同），于是一个并发块里全是同服务
/// 器的节点——等于自己打自己：首包排队、远端瞬时限流，实测表现为「并发一大
/// 面积失败、串行却几乎全通」（吞吐批 2026-12-09 复现）。
///
/// 本模块把 tag 序列按 server 分组后轮转交错（round-robin interleave），每轮
/// 从每个还有剩余元素的组里各取一个，使同组节点在输出序列中尽量分散。
/// 只要不同 server 数 ≥ w 且**每组元素数也不少于 w**，任意长度为 w 的窗口内
/// 即两两不同 server；组内元素少于 w 时（如 A×1、B×1、C×5），组耗尽后同组节点
/// 必然相邻，物理上无法避免，算法只能把冲突降到最低。
///
/// # 局限
///
/// 只按订阅里的 `server` 字段（域名）区分。泛解析随机前缀解析到同 IP 的场景
/// （`server` 是随机子域）按域名分不开；要彻底需按解析 IP 分组，但调度期做
/// DNS 解析的成本与时效都不划算，留待实测证据充分再议。
use std::collections::HashMap;

/// 分组键：去空白 + 小写；server 缺失的节点各自独立成组（宁可打散，也不能
/// 默认它们同机——未知不等于相同）。
fn server_key(tag: &str, server: Option<&str>) -> String {
    match server.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => s.to_ascii_lowercase(),
        None => format!("\u{1}unknown\u{1}{}", tag),
    }
}

/// 按出口服务器轮转交错重排 tag。
///
/// - 确定性：分组顺序 = server 首次出现顺序，每轮也从左到右各取一个，
///   不引入随机（同一批输入恒定，便于复现与日志对照）；
/// - 退化安全：只有 1 个分组（全部同服务器 / 全部未知）时原样返回；
/// - `server_of` 缺 tag 时按「未知」处理（独立成组）。
pub fn diversify_tags_by_server(
    tags: &[String],
    server_of: &HashMap<String, Option<String>>,
) -> Vec<String> {
    if tags.len() <= 1 {
        return tags.to_vec();
    }

    // 分组（Vec 保序 + HashMap 建索引，避免依赖 IndexMap）
    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, Vec<String>> = HashMap::new();
    for tag in tags {
        let key = server_key(tag, server_of.get(tag).and_then(|s| s.as_deref()));
        if let Some(group) = groups.get_mut(&key) {
            group.push(tag.clone());
        } else {
            order.push(key.clone());
            groups.insert(key, vec![tag.clone()]);
        }
    }
    if order.len() <= 1 {
        return tags.to_vec();
    }

    // 轮转交错：每轮从每个非空分组取一个，组间保持首次出现顺序
    let mut queues: Vec<std::collections::VecDeque<String>> = order
        .iter()
        .map(|k| groups.remove(k).unwrap().into())
        .collect();
    let mut out = Vec::with_capacity(tags.len());
    while !queues.is_empty() {
        queues.retain_mut(|q| {
            if let Some(tag) = q.pop_front() {
                out.push(tag);
            }
            !q.is_empty()
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn servers(map: &[(&str, &str)]) -> HashMap<String, Option<String>> {
        map.iter()
            .map(|(tag, server)| (tag.to_string(), Some(server.to_string())))
            .collect()
    }

    #[test]
    fn interleave_round_robin_places_groups_in_first_appearance_order() {
        // A=[t1,t2,t3]、B=[t4,t5] → 轮1 t1,t4；轮2 t2,t5；轮3 t3
        let input = tags(&["t1", "t2", "t3", "t4", "t5"]);
        let map = servers(&[("t1", "A"), ("t2", "A"), ("t3", "A"), ("t4", "B"), ("t5", "B")]);
        assert_eq!(
            diversify_tags_by_server(&input, &map),
            tags(&["t1", "t4", "t2", "t5", "t3"])
        );
    }

    #[test]
    fn window_contains_no_same_server_when_groups_are_enough() {
        // 用户诉求的形式化：任意长度 w 窗口内服务器两两不同（组数 ≥ w 时）
        let input: Vec<String> = (0..30)
            .map(|i| format!("t{}", i))
            .collect();
        let map: HashMap<String, Option<String>> = (0..30)
            .map(|i| (format!("t{}", i), Some(format!("server-{}", i % 3))))
            .collect();
        let out = diversify_tags_by_server(&input, &map);
        assert_eq!(out.len(), input.len());
        let host = |tag: &str| map.get(tag).cloned().flatten().unwrap();
        for w in out.windows(3) {
            let mut seen = std::collections::HashSet::new();
            for tag in w {
                assert!(
                    seen.insert(host(tag)),
                    "窗口 {:?} 内出现同服务器节点 {}",
                    w,
                    host(tag)
                );
            }
        }
    }

    #[test]
    fn single_group_degrades_to_original_order() {
        let input = tags(&["t1", "t2", "t3"]);
        let map = servers(&[("t1", "same"), ("t2", "same"), ("t3", "same")]);
        assert_eq!(diversify_tags_by_server(&input, &map), input);
    }

    #[test]
    fn unknown_servers_are_independent_and_keep_input_order() {
        // server 缺失：每个节点独立成组，轮转等价原序（不会把未知误当同机）
        let input = tags(&["t1", "t2", "t3"]);
        let out = diversify_tags_by_server(&input, &HashMap::new());
        assert_eq!(out, input);
    }

    #[test]
    fn uneven_groups_spread_until_exhausted() {
        // 组大小不均（A×1、B×1、C×3）：前两轮各自不重复，C 耗尽后剩元素
        // 只能相邻——把真实行为钉住，避免注释/注释式断言夸大保证
        let input = tags(&["a1", "c1", "c2", "b1", "c3"]);
        let map = servers(&[
            ("a1", "A"),
            ("b1", "B"),
            ("c1", "C"),
            ("c2", "C"),
            ("c3", "C"),
        ]);
        assert_eq!(
            diversify_tags_by_server(&input, &map),
            tags(&["a1", "c1", "b1", "c2", "c3"])
        );
        // 任意窗口都不丢元素、不改大小
        assert_eq!(diversify_tags_by_server(&input, &map).len(), input.len());
    }

    #[test]
    fn empty_and_single_element_pass_through() {
        let map = HashMap::new();
        assert!(diversify_tags_by_server(&[], &map).is_empty());
        let one = tags(&["only"]);
        assert_eq!(diversify_tags_by_server(&one, &map), one);
    }

    #[test]
    fn missing_tag_entry_is_treated_as_unknown_not_dropped() {
        // server_of 缺 tag：按未知独立成组，元素一个都不能丢
        let input = tags(&["a", "b"]);
        let map = servers(&[("a", "A")]); // b 缺失
        let out = diversify_tags_by_server(&input, &map);
        assert_eq!(out.len(), 2);
        assert!(out.contains(&"a".to_string()) && out.contains(&"b".to_string()));
    }
}
