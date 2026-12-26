use lean_net::ClientConfig;

use super::*;
use crate::security::Embedding;

fn client(profile: Profile) -> Arc<Client> {
    Arc::new(Client::new(ClientConfig { profile: Some(profile), ..ClientConfig::default() }))
}

fn url(text: &str) -> Url {
    Url::parse(text).unwrap()
}

#[test]
fn nothing_is_left_of_a_profile_that_is_closed() {
    let c = client(Profile::ephemeral());
    let page = PageSecurity::new(&url("https://a.test/"), &[], None);
    welcome(&c, &page, false);
    let hub = Arc::downgrade(&page.guest().unwrap().hub);
    drop(page);
    assert!(hub.upgrade().is_some());
    drop(c);
    assert!(hub.upgrade().is_none());
}
