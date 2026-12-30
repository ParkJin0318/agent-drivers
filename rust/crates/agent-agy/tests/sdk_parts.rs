mod support;

use agent_agy::agy_session_store;
use support::temporary;

mod 지난_세션_저장소 {
    use super::*;

    #[test]
    fn agy_대화와_제목_걸기는_프로세스_없이_하지_못한다고_답한다_부르는_쪽이_이어_열어_읽는다() {
        let home = temporary();
        let store = agy_session_store(&home.path(&[]));
        assert!(store.list("/tmp/repo", None).unwrap().is_empty());
        assert!(store.info("c1", "/tmp/repo").unwrap().is_none());
        assert!(store.read("c1", "/tmp/repo").unwrap().is_none());
        assert!(!store.rename("c1", "/tmp/repo", "제목").unwrap());
    }
}
