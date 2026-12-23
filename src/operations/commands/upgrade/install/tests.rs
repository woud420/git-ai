use super::*;

#[test]
fn test_verify_sha256_success() {
    let content = b"hello world";
    // SHA256 of "hello world"
    let expected = "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9";
    assert!(verify_sha256(content, expected).is_ok());
}

#[test]
fn test_verify_sha256_case_insensitive() {
    let content = b"hello world";
    let expected_upper = "B94D27B9934D3E08A52E52D7DA7DABFAC484EFE37A5380EE9088F7ACE2EFCDE9";
    assert!(verify_sha256(content, expected_upper).is_ok());
}

#[test]
fn test_verify_sha256_mismatch() {
    let content = b"hello world";
    let wrong_hash = "0000000000000000000000000000000000000000000000000000000000000000";
    let result = verify_sha256(content, wrong_hash);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("Checksum mismatch"));
}

#[test]
fn test_verify_sha256_empty_content() {
    let content = b"";
    // SHA256 of empty string
    let expected = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    assert!(verify_sha256(content, expected).is_ok());
}

#[test]
fn test_parse_checksums_valid_format() {
    let content = "594de6cf107e8ffb6efd9029bf727b465ab55a9b4c4c3995eb3e628c857dc423  git-ai-linux-arm64\n\
                   88db3c0c7fc62a815579ec0ca42535c2b83ab18d9e3af8efe345dee96677b1d8  git-ai-linux-x64\n\
                   75d1692d347c3e08a208dc6373df4cee2b5ffd0e2aee62ccb1bb47aae866b2c8  install.sh";

    let checksums = parse_checksums(content);
    assert_eq!(checksums.len(), 3);
    assert_eq!(
        checksums.get("git-ai-linux-arm64"),
        Some(&"594de6cf107e8ffb6efd9029bf727b465ab55a9b4c4c3995eb3e628c857dc423".to_string())
    );
    assert_eq!(
        checksums.get("git-ai-linux-x64"),
        Some(&"88db3c0c7fc62a815579ec0ca42535c2b83ab18d9e3af8efe345dee96677b1d8".to_string())
    );
    assert_eq!(
        checksums.get("install.sh"),
        Some(&"75d1692d347c3e08a208dc6373df4cee2b5ffd0e2aee62ccb1bb47aae866b2c8".to_string())
    );
}

#[test]
fn test_parse_checksums_with_extensions() {
    let content = "23c693a25f4f2e99463c911e67d534ae17cbd9b98513aa65f0ae9da861775d54  git-ai-windows-x64.exe\n\
                   f895af791eb30f6b074b2ab9f0f803e91230b084f5864befcb51ee9ced752adf  install.ps1";

    let checksums = parse_checksums(content);
    assert_eq!(checksums.len(), 2);
    assert!(checksums.contains_key("git-ai-windows-x64.exe"));
    assert!(checksums.contains_key("install.ps1"));
}

#[test]
fn test_parse_checksums_empty_input() {
    let checksums = parse_checksums("");
    assert!(checksums.is_empty());
}

#[test]
fn test_parse_checksums_whitespace_lines() {
    let content = "  \n\nhash  file\n  \n";
    let checksums = parse_checksums(content);
    assert_eq!(checksums.len(), 1);
    assert_eq!(checksums.get("file"), Some(&"hash".to_string()));
}

#[test]
fn test_parse_checksums_ignores_invalid_lines() {
    // Lines with single space or no space should be ignored
    let content = "valid  file1\ninvalid file2\nalsovalid  file3";
    let checksums = parse_checksums(content);
    assert_eq!(checksums.len(), 2);
    assert!(checksums.contains_key("file1"));
    assert!(checksums.contains_key("file3"));
    assert!(!checksums.contains_key("file2"));
}

#[test]
fn test_parse_checksums_multiple_spaces() {
    // Format requires exactly two spaces between hash and filename
    // More spaces should still work because split_once("  ") matches the first occurrence
    let content = "abc123  file_with_spaces.txt";
    let checksums = parse_checksums(content);
    assert_eq!(checksums.len(), 1);
    assert_eq!(
        checksums.get("file_with_spaces.txt"),
        Some(&"abc123".to_string())
    );
}

#[test]
fn test_verify_sha256_with_binary_content() {
    let content = b"\x00\x01\x02\x03\xff\xfe";
    let mut hasher = sha2::Sha256::new();
    hasher.update(content);
    let expected = crate::hex::encode(&hasher.finalize());
    assert!(verify_sha256(content, &expected).is_ok());
}
