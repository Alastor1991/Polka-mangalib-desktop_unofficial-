//! Ядро Полки: всё, что не зависит от интерфейса. База, загрузчик, библиотека на
//! диске, синхронизация с аккаунтом, уведомления и сообщения, запуск плеера, вход,
//! а также состояние экранов всех областей сайта: от каталога до форума и карточек.
//! Интерфейс (сейчас iced, дальше Slint) только показывает данные ядра и передаёт
//! ему действия.

pub mod bookmarks;
pub mod cards;
pub mod catalog;
pub mod chat;
pub mod collections;
pub mod comment_write;
pub mod comments;
pub mod config;
pub mod contacts;
mod context;
pub mod db;
pub mod downloads;
pub mod epub;
pub mod extras;
pub mod faq;
pub mod feeds;
pub mod forum;
pub mod inbox;
pub mod library;
pub mod paging;
pub mod palette;
pub mod player;
pub mod profile;
pub mod ranobe;
pub mod reader;
pub mod reports;
pub mod search;
pub mod secrets;
pub mod session;
pub mod shelf;
pub mod sync;
pub mod title;
pub mod titles;
pub mod trade;
pub mod voices;

pub use context::Core;
