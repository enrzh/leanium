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
    // Threads of the client may need a moment.
    let end = std::time::Instant::now() + Duration::from_secs(10);
    while hub.upgrade().is_some() {
        assert!(std::time::Instant::now() < end, "the hub is still there");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_frame_stays_a_third_party_when_its_data_is_cleared() {
    let c = client(Profile::ephemeral());
    let top = PageSecurity::new(&url("https://top.test/"), &[], None);
    let page = Embedding::new(&top, None).document(&url("https://a.test/"), &[], None);
    welcome(&c, &page, false);
    let guest = page.guest().unwrap();
    let framing = || lock(&guest.hub.state).parts.get(&guest.place).map(|p| p.framing.is_some());
    assert_eq!(framing(), Some(true));
    clear(c.profile(), &|_, _| true);
    assert_eq!(framing(), None);
    guest.told(ServiceNote::new("list", 1, Vec::new()), &page).unwrap();
    assert_eq!(framing(), Some(true));
}
