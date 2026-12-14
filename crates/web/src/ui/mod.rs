mod art;
mod page;

pub use art::router as art_router;
pub use page::{HEAD_SLOT, Nav, SIDEBAR_SLOT, render};
