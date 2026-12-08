//! The sites list and the folder's site.

use rustdrive_domain::SiteTarget;

use super::*;
use crate::error::ErrorCode;
use crate::ports::page::PageRequest;
use crate::usecases::sites::list::{get_folder_site, list_sites};

#[tokio::test]
async fn members_list_their_own_sites_and_admins_every_site() {
    let s = setup().await;
    publish(&s, request(&s, SiteTarget::Rustdrive, "handbook")).await;
    let page = PageRequest::first(10);
    let alice = s.world.ctx("alice");
    let mine = list_sites(&s.world.services, &alice, &page).await.unwrap();
    assert_eq!(mine.items.len(), 1);
    assert_eq!(mine.items[0].site.slug.as_str(), "handbook");
    assert_eq!(mine.items[0].file_count, 2);
    let bob = s.world.ctx("bob");
    let none = list_sites(&s.world.services, &bob, &page).await.unwrap();
    assert_eq!(none.items.len(), 0);
    let admin = s.world.admin_ctx("root");
    let all = list_sites(&s.world.services, &admin, &page).await.unwrap();
    assert_eq!(all.items.len(), 1);
}

#[tokio::test]
async fn the_folder_site_needs_read_access() {
    let s = setup().await;
    let alice = s.world.ctx("alice");
    let none = get_folder_site(&s.world.services, &alice, s.folder.id).await;
    assert_eq!(none.unwrap_err().code(), ErrorCode::NotFound);
    publish(&s, request(&s, SiteTarget::Rustdrive, "handbook")).await;
    let view = get_folder_site(&s.world.services, &alice, s.folder.id)
        .await
        .unwrap();
    assert_eq!(view.url, "https://handbook.sites.localhost");
    let bob = s.world.ctx("bob");
    let hidden = get_folder_site(&s.world.services, &bob, s.folder.id).await;
    assert_eq!(hidden.unwrap_err().code(), ErrorCode::NotFound);
}
