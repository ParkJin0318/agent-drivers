mod support;

use agent_agy::prepare_agy_workspace;
use agent_core::set_app_name;
use support::{exists, names, pack, read_json, temporary};

#[test]
fn 앱_이름이_관문_훅의_이름과_플러그인_표식을_정한다_다른_앱의_표식이_붙은_플러그인은_거두지_않는다() {
    let root = temporary();
    let workspace = root.path(&["workspace"]);
    let source = pack(&root, "notes");
    set_app_name("acme").unwrap();
    prepare_agy_workspace(&workspace, Some("/bin/acme hook"), &[source], &[]).unwrap();
    let hooks = read_json(&root.path(&["workspace", ".agents", "hooks.json"]));
    assert_eq!(hooks.as_object().unwrap().keys().collect::<Vec<_>>(), ["acme"]);
    assert!(exists(&root.path(&["workspace", ".agents", "plugins", "notes", ".acme-pack"])));
    set_app_name("agent-drivers").unwrap();
    prepare_agy_workspace(&workspace, None, &[], &[]).unwrap();
    assert_eq!(names(&root.path(&["workspace", ".agents", "plugins"])), ["notes"]);
    assert!(set_app_name("Acme App").is_err());
}
