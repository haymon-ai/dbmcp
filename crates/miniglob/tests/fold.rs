//! `fold` lowercases one character at a time.

use dbmcp_miniglob::fold;

#[test]
fn fold_lowercases_every_character() {
    assert_eq!(fold("Shop_Users"), "shop_users");
    assert_eq!(fold("ÄRZTE"), "ärzte");
}
