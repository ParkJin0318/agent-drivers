use std::cell::RefCell;
use std::rc::Rc;

use agent_core::promise::promise;
use futures::future::join_all;
use indexmap::IndexSet;
use jskit::Result;
use jskit::rt::LocalFuture;

pub trait BlankPeer {
    fn forget(&self, conversation_id: &str) -> LocalFuture<Result<bool>>;
}

struct Owed {
    peer: Rc<dyn BlankPeer>,
    conversations: IndexSet<String>,
}

#[derive(Default)]
pub struct AgyBlanks {
    owed: RefCell<Vec<Owed>>,
}

thread_local! {
    static SHARED: Rc<AgyBlanks> = AgyBlanks::new();
}

impl AgyBlanks {
    pub fn new() -> Rc<Self> {
        Rc::new(AgyBlanks::default())
    }

    pub fn shared() -> Rc<Self> {
        SHARED.with(Rc::clone)
    }

    pub fn join(&self, peer: &Rc<dyn BlankPeer>) {
        let mut owed = self.owed.borrow_mut();
        if !owed.iter().any(|entry| Rc::ptr_eq(&entry.peer, peer)) {
            owed.push(Owed { peer: peer.clone(), conversations: IndexSet::new() });
        }
    }

    pub fn leave(&self, peer: &Rc<dyn BlankPeer>) {
        let left = {
            let mut owed = self.owed.borrow_mut();
            owed.iter().position(|entry| Rc::ptr_eq(&entry.peer, peer)).map(|at| owed.remove(at))
        };
        drop(left);
    }

    pub fn discarded(self: &Rc<Self>, conversation_id: &str, owner: &Rc<dyn BlankPeer>) -> LocalFuture<()> {
        let peers: Vec<Rc<dyn BlankPeer>> = self.owed.borrow().iter().map(|entry| entry.peer.clone()).filter(|peer| !Rc::ptr_eq(peer, owner)).collect();
        let payments: Vec<_> = peers
            .into_iter()
            .map(|peer| {
                self.with_owed(&peer, |conversations| {
                    conversations.insert(conversation_id.to_owned());
                });
                self.pay(peer, conversation_id.to_owned())
            })
            .collect();
        promise(async move {
            join_all(payments).await;
        })
    }

    pub fn settle(self: &Rc<Self>, peer: &Rc<dyn BlankPeer>) -> LocalFuture<()> {
        let conversations: Vec<String> = self
            .owed
            .borrow()
            .iter()
            .find(|entry| Rc::ptr_eq(&entry.peer, peer))
            .map(|entry| entry.conversations.iter().cloned().collect())
            .unwrap_or_default();
        let payments: Vec<_> = conversations.into_iter().map(|conversation_id| self.pay(peer.clone(), conversation_id)).collect();
        promise(async move {
            join_all(payments).await;
        })
    }

    fn pay(self: &Rc<Self>, peer: Rc<dyn BlankPeer>, conversation_id: String) -> LocalFuture<()> {
        let blanks = self.clone();
        promise(async move {
            if peer.forget(&conversation_id).await.unwrap_or(false) {
                blanks.with_owed(&peer, |conversations| {
                    conversations.shift_remove(&conversation_id);
                });
            }
        })
    }

    fn with_owed(&self, peer: &Rc<dyn BlankPeer>, change: impl FnOnce(&mut IndexSet<String>)) {
        if let Some(entry) = self.owed.borrow_mut().iter_mut().find(|entry| Rc::ptr_eq(&entry.peer, peer)) {
            change(&mut entry.conversations);
        }
    }
}
