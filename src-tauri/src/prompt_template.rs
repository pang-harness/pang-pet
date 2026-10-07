//! 极小提示词模板渲染器（`{{var}}` + `{{#if var}}…{{/if}}`）
//!
//! 为什么不用模板引擎：桌宠端只需要把「宠物名 / 个性化文本 / 任务」三段拼起来，
//! 引一整套模板库（tera/askama/handlebars）为三个占位符付出的编译期与二进制体积
//! 代价不成比例。而 Jinja2 那种「解析正文所有花括号」的做法更不能碰——任务正文里
//! 满是 JSON、代码块和 Markdown，花括号会被当语法吃掉。
//!
//! 语法只有两种，且**只识别完整标识符**：
//! - `{{ var }}`  → 变量替换；未提供时替换为空串（不留 `{{ var }}` 残渣）
//! - `{{#if var}}…{{/if}}` → 变量非空时保留内容，为空时整段丢弃（不含 else 分支）
//!
//! 服务端 `server/prompts/__init__.py` 用的是同一套思路（`{{var}}` + `@include()`），
//! 两边刻意保持一致的变量命名习惯，便于对照排查。

use std::collections::HashMap;

/// 变量表：值为空字符串的条目在 `{{#if}}` 里视为假
pub type Vars = HashMap<String, String>;

/// 渲染结果：文本 + 是否发生了渲染（用于决定要不要落回默认模板）
pub fn render(template: &str, vars: &Vars) -> String {
    match try_render(template, vars) {
        Some(text) => text,
        None => template.to_string(),
    }
}

/// 严格渲染：模板语法不合法时返回 `None`，由调用方回落到内置默认文案。
///
/// 之所以要「严格」这一档：模板文件是用户/AI 可编辑的，语法坏掉时静默输出
/// 半成品提示词，比直接用内置文案糟糕得多。
pub fn try_render(template: &str, vars: &Vars) -> Option<String> {
    let mut out = String::with_capacity(template.len() + 64);
    let mut rest = template;

    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let tail = &rest[start + 2..];
        let end = tail.find("}}")?;
        let tag = tail[..end].trim();

        // 孤立的 {{ /if }}：开标签丢了，必须报错而不是悄悄忽略
        if tag == "/if" {
            return None;
        }

        // {{#if var}}…{{/if}}
        if let Some(name) = tag.strip_prefix("#if") {
            let name = name.trim();
            if name.is_empty() || !is_ident(name) {
                return None;
            }
            let after_tag = &tail[end + 2..];
            // 闭合处 = (块体结束下标, 闭合标签之后的下标)
            let (body_end, mut block_end) = find_matching_if(after_tag)?;

            let keep = truthy(vars.get(name));
            let raw_body = &after_tag[..body_end];

            // 「独占行」判定（Jinja/Mustache 的 standalone 规则）：
            // 开标签前本行只剩空白，且开标签后紧跟换行；闭合标签后同样只剩换行。
            // 只有这种写法才整块连行处理，否则 "A\n{{#if x}}y{{/if}}\nB" 里的
            // y 会被判定成独占行而把两个换行都吃掉，A 与 B 就粘在一起了。
            let open_standalone = line_prefix_is_blank(&out) && starts_with_newline(after_tag);
            let close_standalone = ends_line(&after_tag[block_end..]);

            if open_standalone {
                strip_trailing_blank_line(&mut out);
            }

            if open_standalone && close_standalone {
                if keep {
                    // 块体独占若干行：去掉块体首尾各一个换行，让内容原样成行
                    let body = trim_one_newline_each_side(raw_body);
                    out.push_str(&render(body, vars));
                    // 补回块体尾换行：内容要另起一行接住闭合标签那一行之后的内容
                    if !body.is_empty() {
                        out.push('\n');
                    }
                }
                // keep=false：整块连同两端的换行一起消失
                block_end = skip_one_newline(&after_tag[block_end..], block_end);
            } else if keep {
                out.push_str(&render(raw_body, vars));
            }
            rest = &after_tag[block_end..];
            continue;
        }

        // {{ var }}
        if !is_ident(tag) {
            return None;
        }
        out.push_str(vars.get(tag).map(String::as_str).unwrap_or(""));
        rest = &tail[end + 2..];
    }

    out.push_str(rest);
    Some(out)
}

/// `out` 当前行在末尾处是否只剩空白（即可以整行裁掉）
fn line_prefix_is_blank(out: &str) -> bool {
    match out.rfind('\n') {
        Some(nl) => out[nl + 1..].trim().is_empty(),
        None => out.trim().is_empty(),
    }
}

/// 开标签之后是否紧跟换行（允许 `\r\n`）
fn starts_with_newline(text: &str) -> bool {
    text.starts_with("\r\n") || text.starts_with('\n')
}

/// 闭合标签之后到下一个换行之间是否只剩空白（含文件结尾）
fn ends_line(text: &str) -> bool {
    match text.find('\n') {
        Some(nl) => text[..nl].trim().is_empty(),
        None => text.trim().is_empty(),
    }
}

/// 裁掉 `out` 末尾那一行的行首空白（不含换行符本身）
///
/// 调用前已由 `line_prefix_is_blank` 确认该行只剩空白；这里只做裁剪。
fn strip_trailing_blank_line(out: &mut String) {
    let start = match out.rfind('\n') {
        Some(nl) => nl + 1,
        None => 0,
    };
    if out[start..].trim().is_empty() {
        out.truncate(start);
    }
}

/// 块体首尾各去掉一个换行（用于「整块独占一行」的情形）
///
/// 只去一层：块体内部有意留的额外空行要保留。
fn trim_one_newline_each_side(body: &str) -> &str {
    let body = body
        .strip_prefix("\r\n")
        .or_else(|| body.strip_prefix('\n'))
        .unwrap_or(body);
    body.strip_suffix("\r\n")
        .or_else(|| body.strip_suffix('\n'))
        .unwrap_or(body)
}

/// 若闭合标签后紧跟一个换行，跳过它
///
/// 条件不成立时整块连行消失；成立时块体内容与下一行自然衔接。
fn skip_one_newline(tail: &str, block_end: usize) -> usize {
    if tail.starts_with("\r\n") {
        block_end + 2
    } else if tail.starts_with('\n') {
        block_end + 1
    } else {
        block_end
    }
}

/// 找到与开标签配对的 `{{/if}}`，返回 `(块体结束下标, 闭合标签之后的下标)`
///
/// 逐个 `{{` 扫描并按开闭计数，因此能正确处理嵌套。正文里的普通 `{{ var }}`
/// 不影响计数，直接跳过。闭合标记允许写成 `{{/if }}`、`{{ /if }}` 等价写法。
fn find_matching_if(text: &str) -> Option<(usize, usize)> {
    let mut depth = 1usize;
    let mut cursor = 0usize;
    while let Some(rel) = text[cursor..].find("{{") {
        let pos = cursor + rel;
        let end = pos + text[pos..].find("}}")?;
        let tag = text[pos + 2..end].trim();
        if tag == "/if" {
            depth -= 1;
            if depth == 0 {
                return Some((pos, end + 2));
            }
        } else if tag.starts_with("#if") && is_ident(tag[3..].trim()) {
            depth += 1;
        }
        cursor = end + 2;
    }
    None
}

/// 条件真值：存在、非空、且不是显式空标记
fn truthy(value: Option<&String>) -> bool {
    match value {
        None => false,
        Some(v) => !v.trim().is_empty(),
    }
}

/// 只接受 `[A-Za-z_][A-Za-z0-9_]*`——与 Python 侧的正则一致，
/// 保证 `{{ {"a":1} }}` 这种正文不会被误判成变量
fn is_ident(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// 构造变量表：`[("pet_name", "蓝胖子")]` 这种字面量列表直接转成 HashMap。
/// 后出现的同名键覆盖先出现的，方便调用方按「基础值 + 可选覆盖」拼装。
pub fn vars_from(pairs: &[(&str, &str)]) -> Vars {
    let mut map = Vars::with_capacity(pairs.len());
    for (key, value) in pairs {
        map.insert((*key).to_string(), (*value).to_string());
    }
    map
}

#[cfg(test)]
mod tests {
    use super::{render, try_render, vars_from};

    #[test]
    fn substitutes_plain_variables() {
        let vars = vars_from(&[("pet_name", "蓝胖子"), ("task", "查天气")]);
        let out = render("你的名字是：{{ pet_name }}\n\n【任务】\n{{ task }}", &vars);
        assert_eq!(out, "你的名字是：蓝胖子\n\n【任务】\n查天气");
    }

    #[test]
    fn missing_variable_becomes_empty_string() {
        let out = render("[{{ nope }}]", &vars_from(&[]));
        assert_eq!(out, "[]", "缺失变量应替换为空串，不能留残渣");
    }

    #[test]
    fn tolerates_missing_spaces() {
        let vars = vars_from(&[("a", "1")]);
        assert_eq!(render("{{a}}|{{  a  }}", &vars), "1|1");
    }

    #[test]
    fn if_block_kept_when_var_present() {
        let vars = vars_from(&[("prefs", "喜欢简短回答")]);
        let out = render(
            "【用户偏好】\n{{#if prefs}}{{ prefs }}{{/if}}\n【任务】",
            &vars,
        );
        assert_eq!(out, "【用户偏好】\n喜欢简短回答\n【任务】");
    }

    #[test]
    fn if_block_dropped_when_var_empty_or_blank() {
        let vars = vars_from(&[("prefs", ""), ("blank", "   \n ")]);
        assert_eq!(render("A{{#if prefs}}X{{/if}}B", &vars), "AB");
        assert_eq!(
            render("A{{#if blank}}X{{/if}}B", &vars),
            "AB",
            "纯空白视为空"
        );
        assert_eq!(render("A{{#if none}}X{{/if}}B", &vars_from(&[])), "AB");
    }

    #[test]
    fn if_block_supports_nesting_and_inner_vars() {
        let vars = vars_from(&[("outer", "o"), ("inner", "i"), ("off", "")]);
        let tpl = "{{#if outer}}[{{#if inner}}{{ inner }}{{/if}}]{{/if}}|{{#if off}}X{{/if}}";
        assert_eq!(render(tpl, &vars), "[i]|");
    }

    #[test]
    fn body_is_skipped_entirely_when_condition_false() {
        // 假分支里的未知变量不能引发错误，也不能泄漏占位符
        let out = render(
            "{{#if off}}{{ unknown_var }}{{/if}}ok",
            &vars_from(&[("off", "")]),
        );
        assert_eq!(out, "ok");
    }

    #[test]
    fn json_braces_in_text_are_untouched() {
        let vars = vars_from(&[("task", r#"解析 {"a": 1} 与 fn main() { println!("x"); }"#)]);
        let tpl = "【任务】\n{{ task }}";
        assert_eq!(render(tpl, &vars), format!("【任务】\n{}", vars["task"]));
    }

    #[test]
    fn template_without_syntax_is_returned_as_is() {
        let out = render("纯文本没有任何占位符", &vars_from(&[]));
        assert_eq!(out, "纯文本没有任何占位符");
    }

    #[test]
    fn standalone_if_block_takes_its_whole_line() {
        // 条件不成立：整块连同所在行消失，不留空行
        assert_eq!(
            render("A\n{{#if b}}\nX\n{{/if}}\nB", &vars_from(&[("b", "")])),
            "A\nB"
        );
        // 条件成立：块体内容保留，行结构不被破坏
        assert_eq!(
            render("A\n{{#if a}}\nX\n{{/if}}\nB", &vars_from(&[("a", "1")])),
            "A\nX\nB"
        );
    }

    #[test]
    fn inline_if_block_keeps_surrounding_text() {
        // 不独占行时不裁剪，行内文本原样保留
        assert_eq!(
            render("前 {{#if b}}X{{/if}} 后", &vars_from(&[("b", "")])),
            "前  后"
        );
        assert_eq!(
            render("前 {{#if a}}X{{/if}} 后", &vars_from(&[("a", "1")])),
            "前 X 后"
        );
    }

    #[test]
    fn if_block_tolerates_whitespace_variants() {
        let vars = vars_from(&[("a", "X"), ("b", "")]);
        // 手写模板时最容易多打一个空格，这些等价写法都要认
        assert_eq!(render("{{#if a}}Y{{/if}}", &vars), "Y");
        assert_eq!(render("{{ #if a }}Y{{ /if }}", &vars), "Y");
        assert_eq!(render("{{#if a }}Y{{/if }}", &vars), "Y");
        assert_eq!(render("{{#if  a}}Y{{/if}}", &vars), "Y");
        assert_eq!(render("{{#if b}}Y{{/if}}", &vars), "");
    }

    #[test]
    fn strict_mode_rejects_broken_syntax() {
        // 变量名不是合法标识符（正文里的 JSON 误入）
        assert_eq!(try_render("{{ {\"a\":1} }}", &vars_from(&[])), None);
        // if 块没有闭合
        assert_eq!(
            try_render("{{#if a}}未闭合", &vars_from(&[("a", "1")])),
            None
        );
        // 孤立的关闭标记
        assert_eq!(try_render("正文 {{/if}}", &vars_from(&[])), None);
        // 占位符没有闭合的 }}
        assert_eq!(try_render("{{ 未闭合", &vars_from(&[])), None);
    }

    #[test]
    fn later_pairs_override_earlier_ones() {
        let vars = vars_from(&[("a", "first"), ("a", "second")]);
        assert_eq!(render("{{ a }}", &vars), "second");
    }
}
