//! Rewrites plugin image sources to `data:` URLs from the package files. Only package-relative
//! paths that exactly match a package file are read. The bytes must be PNG, JPEG or WebP, and both
//! the asset and the rewritten tree have a byte budget. The budget is charged with each data URL's
//! encoded size before that URL is allocated, so an oversize set stops at the first overflow.
use super::dto::host_error;
use base64::{engine::general_purpose::STANDARD, Engine};
use peppy_plugin_api::{HostError, HostErrorCode, UiNode, UiTree};
use peppy_plugin_package::{image_mime, PackageFile};

pub const MAX_IMAGE_ASSET_BYTES: usize = 512 * 1024;
pub const MAX_REWRITTEN_TREE_BYTES: usize = 4 * 1024 * 1024;

/// Rewrites every image node `src` (a package-relative asset path) to a `data:` URL from `files`.
/// The tree is replaced only when every image and the serialized result pass; on error it is left
/// unchanged.
pub fn rewrite_image_sources(tree: &mut UiTree, files: &[PackageFile]) -> Result<(), HostError> {
    rewrite_budgeted(tree, files, MAX_REWRITTEN_TREE_BYTES, &mut |_| {})
}

/// [`rewrite_image_sources`] with an explicit budget. `on_allocate` receives the encoded length of
/// each data URL just before it is allocated; tests use it to prove the refusal comes first.
fn rewrite_budgeted(
    tree: &mut UiTree,
    files: &[PackageFile],
    limit: usize,
    on_allocate: &mut dyn FnMut(usize),
) -> Result<(), HostError> {
    let mut rewriter = Rewriter {
        files,
        limit,
        used: serialized_len(tree)?,
        on_allocate,
    };
    if rewriter.used > limit {
        return Err(too_large());
    }
    let mut rewritten = tree.clone();
    rewriter.node(&mut rewritten.root)?;
    if serialized_len(&rewritten)? > limit {
        return Err(too_large());
    }
    *tree = rewritten;
    Ok(())
}

/// Walks the tree and charges every data URL against the budget before it is allocated.
struct Rewriter<'a> {
    files: &'a [PackageFile],
    limit: usize,
    /// Serialized size of the tree as it would stand after the rewrites made so far.
    used: usize,
    on_allocate: &'a mut dyn FnMut(usize),
}

impl Rewriter<'_> {
    /// Only nodes that can hold children are walked. `Image` is the only node kind that carries a
    /// package path.
    fn node(&mut self, node: &mut UiNode) -> Result<(), HostError> {
        match node {
            UiNode::Image { src, .. } => self.image(src),
            UiNode::Stack { children, .. }
            | UiNode::Row { children, .. }
            | UiNode::Form { children, .. } => {
                children.iter_mut().try_for_each(|child| self.node(child))
            }
            _ => Ok(()),
        }
    }

    /// Charges the encoded data URL, with its JSON quotes, in place of the path it replaces. The
    /// refusal happens before the URL is built, so an oversize set never allocates past the cap.
    fn image(&mut self, src: &mut String) -> Result<(), HostError> {
        let (file, mime) = checked_asset(self.files, src)?;
        let encoded = data_url_len(mime, file.bytes.len());
        let next = self
            .used
            .saturating_sub(src.len() + 2)
            .saturating_add(encoded + 2);
        if next > self.limit {
            return Err(too_large());
        }
        (self.on_allocate)(encoded);
        self.used = next;
        *src = format!("data:{mime};base64,{}", STANDARD.encode(&file.bytes));
        Ok(())
    }
}

/// The package file behind a path, with its image type, after every path and size check.
fn checked_asset<'a>(
    files: &'a [PackageFile],
    path: &str,
) -> Result<(&'a PackageFile, &'static str), HostError> {
    if !is_package_relative(path) {
        return Err(invalid("An image source must be a package-relative path."));
    }
    let file = files.iter().find(|file| file.path == path).ok_or_else(|| {
        host_error(
            HostErrorCode::NotFound,
            "An image source is not in the package.",
        )
    })?;
    if file.bytes.len() > MAX_IMAGE_ASSET_BYTES {
        return Err(host_error(
            HostErrorCode::LimitExceeded,
            "An image asset exceeds 512 KiB.",
        ));
    }
    let mime = image_mime(&file.bytes)
        .ok_or_else(|| invalid("An image source is not a PNG, JPEG or WebP file."))?;
    Ok((file, mime))
}

/// Length of `data:{mime};base64,{payload}` for `bytes` input bytes, without building it.
fn data_url_len(mime: &str, bytes: usize) -> usize {
    "data:".len() + mime.len() + ";base64,".len() + 4 * bytes.div_ceil(3)
}

/// Counts serialized bytes without allocating the serialization.
fn serialized_len(tree: &UiTree) -> Result<usize, HostError> {
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter(0);
    serde_json::to_writer(&mut counter, tree)
        .map_err(|_| invalid("The tree cannot be serialized."))?;
    Ok(counter.0)
}

fn too_large() -> HostError {
    host_error(
        HostErrorCode::LimitExceeded,
        "The tree exceeds 4 MiB after image rewrite.",
    )
}

/// Refuses absolute paths, backslashes, drive prefixes, and empty, `.` or `..` segments before the
/// path is compared with any package file.
fn is_package_relative(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\\')
        && path.as_bytes().get(1) != Some(&b':')
        && path
            .split('/')
            .all(|segment| !matches!(segment, "" | "." | ".."))
}

fn invalid(message: &str) -> HostError {
    host_error(HostErrorCode::InvalidArgs, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

    fn png(total: usize) -> Vec<u8> {
        let mut bytes = PNG_SIGNATURE.to_vec();
        bytes.resize(total, 0);
        bytes
    }

    fn file(path: &str, bytes: Vec<u8>) -> PackageFile {
        PackageFile {
            path: path.into(),
            bytes,
        }
    }

    fn image(src: &str) -> UiNode {
        UiNode::Image {
            src: src.into(),
            alt: "Chart".into(),
            width: None,
            height: None,
        }
    }

    fn tree(root: UiNode) -> UiTree {
        UiTree { version: 1, root }
    }

    fn code_of(result: Result<(), HostError>) -> HostErrorCode {
        result.unwrap_err().code
    }

    /// `count` stacked images, each pointing at a 512 KiB package file `p{index}.png`.
    fn stacked_images(count: usize) -> (UiTree, Vec<PackageFile>) {
        let files = (0..count)
            .map(|index| file(&format!("p{index}.png"), png(MAX_IMAGE_ASSET_BYTES)))
            .collect();
        let children = (0..count)
            .map(|index| image(&format!("p{index}.png")))
            .collect();
        let tree = tree(UiNode::Stack {
            gap: None,
            children,
        });
        (tree, files)
    }

    #[test]
    fn rewrites_every_image_node_including_nested_ones() {
        let bytes = png(64);
        let webp = b"RIFF\0\0\0\0WEBPVP8 \0\0\0\0".to_vec();
        let files = [file("a.png", bytes.clone()), file("img/b.webp", webp)];
        let mut tree = tree(UiNode::Stack {
            gap: None,
            children: vec![
                image("a.png"),
                UiNode::Row {
                    gap: None,
                    align: None,
                    wrap: None,
                    children: vec![image("img/b.webp")],
                },
                UiNode::Form {
                    id: "form".into(),
                    submit_label: "Save".into(),
                    children: vec![image("a.png")],
                },
            ],
        });
        rewrite_image_sources(&mut tree, &files).unwrap();
        let json = serde_json::to_string(&tree).unwrap();
        let png_url = format!("data:image/png;base64,{}", STANDARD.encode(&bytes));
        assert_eq!(json.matches(&png_url).count(), 2);
        assert!(!json.contains("\"a.png\""));
        assert!(json.contains("data:image/webp;base64,"));
    }

    #[test]
    fn refuses_paths_that_are_not_in_the_package() {
        let files = [file("a.png", png(16))];
        let mut tree = tree(image("missing.png"));
        assert_eq!(
            code_of(rewrite_image_sources(&mut tree, &files)),
            HostErrorCode::NotFound
        );
    }

    #[test]
    fn refuses_traversal_and_absolute_paths_even_when_a_file_has_that_name() {
        for name in [
            "../secret.png",
            "/abs.png",
            "img/../a.png",
            "./a.png",
            "img//a.png",
            "img\\a.png",
            "C:a.png",
        ] {
            let files = [file(name, png(16))];
            let mut tree = tree(image(name));
            assert_eq!(
                code_of(rewrite_image_sources(&mut tree, &files)),
                HostErrorCode::InvalidArgs,
                "{name}"
            );
        }
    }

    #[test]
    fn refuses_non_image_bytes() {
        let files = [file(
            "a.png",
            b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>".to_vec(),
        )];
        let mut tree = tree(image("a.png"));
        assert_eq!(
            code_of(rewrite_image_sources(&mut tree, &files)),
            HostErrorCode::InvalidArgs
        );
    }

    #[test]
    fn accepts_an_asset_of_exactly_512_kib_and_refuses_one_byte_more() {
        let exact = [file("a.png", png(MAX_IMAGE_ASSET_BYTES))];
        assert!(rewrite_image_sources(&mut tree(image("a.png")), &exact).is_ok());
        let over = [file("a.png", png(MAX_IMAGE_ASSET_BYTES + 1))];
        assert_eq!(
            code_of(rewrite_image_sources(&mut tree(image("a.png")), &over)),
            HostErrorCode::LimitExceeded
        );
    }

    #[test]
    fn refuses_trees_over_4_mib_after_rewrite() {
        // One 512 KiB asset becomes about 683 KiB of base64, so six of them pass 4 MiB and five fit.
        let (mut five, files) = stacked_images(5);
        assert!(rewrite_image_sources(&mut five, &files).is_ok());
        let (mut six, files) = stacked_images(6);
        assert_eq!(
            code_of(rewrite_image_sources(&mut six, &files)),
            HostErrorCode::LimitExceeded
        );
    }

    #[test]
    fn an_oversize_image_set_is_refused_before_the_next_allocation() {
        // Each 512 KiB asset encodes to about 683 KiB. Five fit under 4 MiB; the sixth must be
        // refused before its data URL is allocated, so only five encoded lengths are reported.
        let (mut tree, files) = stacked_images(10);
        let before = serde_json::to_string(&tree).unwrap();
        let mut allocated = Vec::new();
        let result = rewrite_budgeted(
            &mut tree,
            &files,
            MAX_REWRITTEN_TREE_BYTES,
            &mut |encoded| allocated.push(encoded),
        );
        assert_eq!(code_of(result), HostErrorCode::LimitExceeded);
        assert_eq!(allocated.len(), 5);
        assert!(allocated.iter().sum::<usize>() <= MAX_REWRITTEN_TREE_BYTES);
        assert_eq!(serde_json::to_string(&tree).unwrap(), before);
    }
}
