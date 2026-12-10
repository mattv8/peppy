pub(super) fn export_declaration(declaration: &str) -> String {
    let mut offset = 0;
    let mut in_comment = false;
    for line in declaration.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if in_comment || trimmed.starts_with("/**") {
            in_comment = !trimmed.contains("*/");
        } else if line.starts_with("type ") {
            return format!(
                "{}export {}",
                &declaration[..offset],
                &declaration[offset..]
            );
        }
        offset += line.len();
    }
    panic!("ts-rs declaration must contain a type declaration");
}

#[cfg(test)]
mod tests {
    use super::export_declaration;

    #[test]
    fn exports_declaration_without_changing_comments_or_nested_types() {
        let declaration = "/**\ntype in a comment\n*/\ntype Example = { type: string }";
        assert_eq!(
            export_declaration(declaration),
            "/**\ntype in a comment\n*/\nexport type Example = { type: string }"
        );
    }
}
