/// Joins ts-rs declarations and marks each top-level `type` declaration as exported.
///
/// Only lines that begin with `type ` are rewritten. Lines inside `/** ... */` doc
/// comments are copied unchanged, so prose that mentions `type ` stays intact.
pub(super) fn export_declarations(declarations: &[String]) -> String {
    let mut exported = String::new();
    let mut in_comment = false;
    for line in declarations.join("\n").split_inclusive('\n') {
        let trimmed = line.trim_start();
        if in_comment || trimmed.starts_with("/**") {
            in_comment = !trimmed.contains("*/");
        } else if line.starts_with("type ") {
            exported.push_str("export ");
        }
        exported.push_str(line);
    }
    exported
}

#[cfg(test)]
mod tests {
    use super::export_declarations;

    #[test]
    fn exports_top_level_declarations_without_touching_comments() {
        let declarations = [
            "/**\ntype in a comment\n*/\ntype Example = { type: string }".to_owned(),
            "type Other = \"a type \"".to_owned(),
        ];
        assert_eq!(
            export_declarations(&declarations),
            "/**\ntype in a comment\n*/\nexport type Example = { type: string }\nexport type Other = \"a type \""
        );
    }
}
