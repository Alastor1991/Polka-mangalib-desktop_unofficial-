//! Страница тайтла без интерфейса: загрузка с запасным вариантом без сети, ветки
//! перевода, состояние глав и серий, «Продолжить», отметки для сайта, задания
//! загрузчика и экспорт. Интерфейс только рисует то, что здесь посчитано.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use libsocial::bookmarks::parse_timecode;
use libsocial::models::{
    Branch, Chapter, ChapterBranch, Episode, EpisodeDetails, Player, PlayerKind, Rating, TitleDetails,
};
use libsocial::{Bookmark, Site};

use crate::context::Core;
use crate::db::{DownloadRow, DownloadState, Progress};
use crate::downloads::DownloadEvent;
use crate::library::{self, ExportChapter, Job, chapter_key, episode_key};
use crate::player::Track;
use crate::reader::ReaderStart;
use crate::sync::Mark;
use crate::titles::{pick_branch, title_row};

/// Всё, что сервер знает о тайтле.
#[derive(Debug, Clone)]
pub struct TitleData {
    pub details: TitleDetails,
    pub chapters: Vec<Chapter>,
    pub branches: Vec<Branch>,
    pub episodes: Vec<Episode>,
    /// Данные собраны из библиотеки на диске, сеть недоступна.
    pub offline: bool,
}

/// Загружает тайтл из сети, а без сети собирает его из библиотеки на диске.
/// Скачанное показывается, только когда до сервера не достучаться, он лежит или
/// просит подождать. На 404 или испорченный ответ возвращается ошибка.
pub async fn load(core: &Core, site: Site, slug: &str) -> libsocial::Result<TitleData> {
    let online = async {
        let details = core.client.title(site, slug).await?;
        let (chapters, branches, episodes) = if site.is_anime() {
            (Vec::new(), Vec::new(), core.client.episodes(slug).await?)
        } else {
            let chapters = core.client.chapters(site, slug).await?;
            let branches = if has_multi(&chapters) {
                core.client.branches(site, details.short.id).await.unwrap_or_default()
            } else {
                Vec::new()
            };
            (chapters, branches, Vec::new())
        };
        Ok::<_, libsocial::Error>(TitleData {
            details,
            chapters,
            branches,
            episodes,
            offline: false,
        })
    };
    match online.await {
        Ok(data) => {
            let _ = core.db.upsert_title(&title_row(site, &data.details));
            Ok(data)
        }
        Err(e) if allows_offline(&e) => offline(core, site, slug).ok_or(e),
        Err(e) => Err(e),
    }
}

fn allows_offline(error: &libsocial::Error) -> bool {
    use libsocial::Error;
    error.is_forbidden()
        || matches!(
            error,
            Error::Network(_) | Error::ServiceDown { .. } | Error::RateLimited { .. }
        )
}

/// Тайтл из библиотеки на диске: карточка из базы и скачанные главы или серии.
pub fn offline(core: &Core, site: Site, slug: &str) -> Option<TitleData> {
    let row = core.db.title(site, slug).ok()??;
    let details: TitleDetails = serde_json::from_str(row.details.as_deref()?).ok()?;
    let downloads = core.db.downloads_for(site, slug).ok()?;
    let mut chapters: Vec<Chapter> = Vec::new();
    let mut episodes = Vec::new();
    for d in downloads.iter().filter(|d| d.state == DownloadState::Done) {
        let Ok(job) = serde_json::from_str::<Job>(&d.job) else {
            continue;
        };
        let item_number = match &job {
            Job::RanobeChapter { item_number, .. } => *item_number,
            _ => None,
        };
        match job {
            Job::Chapter {
                chapter_id,
                volume,
                number,
                branch_id,
                item_id,
            }
            | Job::RanobeChapter {
                chapter_id,
                volume,
                number,
                branch_id,
                item_id,
                ..
            } => {
                let branch = ChapterBranch {
                    id: item_id.unwrap_or(chapter_id),
                    branch_id,
                    created_at: None,
                    teams: Vec::new(),
                    user: None,
                    restricted_view: None,
                    expired_type: None,
                };
                // На диске у каждой ветки свой каталог, в списке у главы одна строка.
                if let Some(chapter) = chapters.iter_mut().find(|c| c.id == chapter_id) {
                    if site.is_ranobe() {
                        chapter.branches.push(branch);
                        chapter.branches_count = chapter.branches.len() as u32;
                    }
                    continue;
                }
                chapters.push(Chapter {
                    id: chapter_id,
                    volume,
                    number,
                    name: None,
                    branches_count: 1,
                    branches: vec![branch],
                    item_number,
                });
            }
            Job::Episode {
                episode_id,
                season,
                number,
                ..
            } => {
                let Ok(ep) = serde_json::from_value::<Episode>(serde_json::json!({
                    "id": episode_id, "season": season, "number": number,
                })) else {
                    continue;
                };
                episodes.push(ep);
            }
        }
    }
    let mut branches = Vec::new();
    if site.is_ranobe() && has_multi(&chapters) {
        let ids: std::collections::BTreeSet<_> = chapters
            .iter()
            .flat_map(|c| &c.branches)
            .filter_map(|b| b.branch_id)
            .collect();
        branches = ids
            .into_iter()
            .map(|id| Branch {
                id,
                name: None,
                teams: Vec::new(),
                notify: false,
                translation_quality_rating: None,
            })
            .collect();
    }
    if site.is_ranobe() && chapters.iter().all(|c| c.item_number.is_some()) {
        chapters.sort_by_key(|c| c.item_number);
    } else {
        chapters.sort_by(|a, b| {
            (a.volume.parse::<f32>().unwrap_or(0.0), a.number_f32())
                .partial_cmp(&(b.volume.parse::<f32>().unwrap_or(0.0), b.number_f32()))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
    }
    Some(TitleData {
        details,
        chapters,
        branches,
        episodes,
        offline: true,
    })
}

/// У тайтла есть главы в нескольких переводах.
pub fn has_multi(chapters: &[Chapter]) -> bool {
    chapters.iter().any(|c| c.branches.len() > 1)
}

/// Насколько прочитана глава или просмотрена серия на этом устройстве.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Read {
    None,
    /// Место чтения или просмотра. Для манги страницы считаются с нуля, для ранобэ абзацы
    /// с единицы, для аниме время в секундах. Нулевой `total` означает, что длина неизвестна.
    Started {
        position: u64,
        total: u64,
    },
    Finished,
}

impl Read {
    fn of(progress: Option<&Progress>) -> Read {
        match progress {
            Some(p) if p.finished => Read::Finished,
            Some(p) => Read::Started {
                position: p.position,
                total: p.total,
            },
            None => Read::None,
        }
    }
}

/// Строка списка глав со всем, что о ней известно.
pub struct ChapterRow<'a> {
    pub chapter: &'a Chapter,
    pub branch: Option<u64>,
    /// Перевод главы в выбранной ветке.
    pub info: Option<&'a ChapterBranch>,
    pub open: bool,
    /// Когда закрытая глава откроется бесплатно (ранний доступ), если известно.
    pub opens_at: Option<&'a str>,
    pub read: Read,
    pub download: Option<&'a DownloadRow>,
}

pub struct EpisodeRow<'a> {
    pub episode: &'a Episode,
    pub read: Read,
    pub download: Option<&'a DownloadRow>,
}

/// Куда ведёт «Продолжить» по закладке на сайте.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resume {
    Chapter {
        /// Id главы в списке (`Chapter::id`).
        chapter_id: u64,
        branch: Option<u64>,
        /// Страница манги или абзац ранобэ с единицы. `None` – с начала главы.
        page: Option<u64>,
        /// Место взято из закладки, поскольку на этом устройстве его ещё не сохраняли.
        from_bookmark: bool,
    },
    Episode {
        episode_id: u64,
        /// Секунда, с которой продолжить.
        secs: Option<u64>,
        /// Команда озвучки из закладки.
        team: Option<u64>,
    },
}

/// Озвучка или перевод серии, из которых можно выбрать.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Team {
    pub id: u64,
    pub name: String,
    /// «озвучка», «субтитры».
    pub translation: String,
}

/// Состояние страницы тайтла после загрузки.
pub struct TitlePage {
    pub site: Site,
    pub slug: String,
    pub data: TitleData,
    /// Выбранная ветка перевода. `None`, если у тайтла одна ветка.
    pub branch: Option<u64>,
    pub newest_first: bool,
    /// Загрузки по ключу элемента.
    pub downloads: HashMap<String, DownloadRow>,
    /// Прогресс по ключу элемента.
    pub progress: HashMap<String, Progress>,
    /// Тайтл в библиотеке на устройстве.
    pub in_library: bool,
    /// Закладка на сайте. `None` – тайтла нет в закладках или ответ ещё не пришёл.
    pub bookmark: Option<Bookmark>,
    /// Ответ о закладке получен.
    pub bookmark_known: bool,
    /// Аниме: команды с собственным плеером и выбранная из них.
    pub teams: Vec<Team>,
    pub team: Option<u64>,
    /// Загруженные серии со списком плееров.
    pub episodes: HashMap<u64, EpisodeDetails>,
    /// Рейтинг до своей оценки, пока запрос в пути.
    rating_before: Option<Option<Rating>>,
}

impl TitlePage {
    pub fn new(core: &Core, site: Site, slug: String, data: TitleData) -> TitlePage {
        let branch = data
            .branches
            .first()
            .map(|b| b.id)
            .filter(|_| has_multi(&data.chapters));
        let mut page = TitlePage {
            site,
            slug,
            data,
            branch,
            newest_first: true,
            downloads: HashMap::new(),
            progress: HashMap::new(),
            in_library: false,
            bookmark: None,
            bookmark_known: false,
            teams: Vec::new(),
            team: None,
            episodes: HashMap::new(),
            rating_before: None,
        };
        page.refresh_local(core);
        page
    }

    /// Перечитывает из базы загрузки, прогресс и флаг библиотеки.
    pub fn refresh_local(&mut self, core: &Core) {
        if let Ok(rows) = core.db.downloads_for(self.site, &self.slug) {
            self.downloads = rows.into_iter().map(|r| (r.item.clone(), r)).collect();
        }
        if let Ok(progress) = core.db.progress_for(self.site, &self.slug) {
            self.progress = progress.into_iter().collect();
        }
        self.in_library = core
            .db
            .title(self.site, &self.slug)
            .ok()
            .flatten()
            .is_some_and(|t| t.in_library);
    }

    pub fn on_download_event(&mut self, e: &DownloadEvent) {
        if e.site != self.site || e.slug != self.slug {
            return;
        }
        if e.removed {
            self.downloads.remove(&e.item);
            return;
        }
        if let Some(row) = self.downloads.get_mut(&e.item) {
            row.state = e.state;
            if e.total > 0 {
                row.done = e.done;
                row.total = e.total;
            }
            row.error = e.error.clone();
        }
    }

    pub fn title_id(&self) -> u64 {
        self.data.details.short.id
    }

    // --- Своя оценка ---

    /// Рейтинг тайтла и своя оценка (`user`, 0 – не оценивал).
    pub fn rating(&self) -> Rating {
        self.data.details.short.rating.clone().unwrap_or_default()
    }

    /// Своя оценка 1–10 сразу, `0` снимает её. Средняя и число оценок
    /// пересчитываются по своей оценке, подпись средней пишется заново, подпись
    /// числа оценок пропадает, если число изменилось. `true` – пора отправить
    /// `Client::rate_title`, его ответ отдают в `rating_saved`, ошибку – в
    /// `rating_failed`. `false`, если оценка та же или прежний запрос ещё в пути:
    /// тогда ничего не меняется, иначе откат первой оценки стёр бы вторую.
    pub fn rate(&mut self, score: u8) -> bool {
        let score = u64::from(score.min(10));
        if self.rating_before.is_some() || self.rating().user == score {
            return false;
        }
        self.rating_before = Some(self.data.details.short.rating.clone());
        let rating = self.data.details.short.rating.get_or_insert_with(Rating::default);
        let total = f64::from(rating.average) * rating.votes as f64;
        let (total, votes) = match (rating.user, score) {
            (0, new) => (total + new as f64, rating.votes + 1),
            (old, 0) => (total - old as f64, rating.votes.saturating_sub(1)),
            (old, new) => (total - old as f64 + new as f64, rating.votes),
        };
        rating.average = if votes > 0 {
            (total.max(0.0) / votes as f64) as f32
        } else {
            0.0
        };
        if votes != rating.votes {
            rating.votes_formatted = None;
        }
        rating.votes = votes;
        rating.user = score;
        rating.average_formatted = Some(format!("{:.1}", rating.average));
        true
    }

    /// Рейтинг из ответа сервера. Подписей сайта в ответе нет: подпись средней
    /// пишется по числу, подпись числа оценок остаётся прежней, если число то же.
    pub fn rating_saved(&mut self, mut rating: Rating) {
        self.rating_before = None;
        let shown = self.rating();
        if rating.average_formatted.is_none() {
            rating.average_formatted = Some(format!("{:.1}", rating.average));
        }
        if rating.votes_formatted.is_none() && rating.votes == shown.votes {
            rating.votes_formatted = shown.votes_formatted;
        }
        self.data.details.short.rating = Some(rating);
    }

    /// Сервер ответил ошибкой: оценка как была.
    pub fn rating_failed(&mut self) {
        if let Some(before) = self.rating_before.take() {
            self.data.details.short.rating = before;
        }
    }

    // --- Главы ---

    pub fn has_multi(&self) -> bool {
        has_multi(&self.data.chapters)
    }

    pub fn branch_of(&self, chapter: &Chapter) -> Option<u64> {
        pick_branch(chapter, self.branch)
    }

    pub fn chapter_key_of(&self, chapter: &Chapter) -> String {
        chapter_key(chapter.id, self.branch_of(chapter))
    }

    fn progress_of(&self, chapter: &Chapter) -> Option<&Progress> {
        self.progress.get(&self.chapter_key_of(chapter))
    }

    fn is_open(&self, chapter: &Chapter) -> bool {
        chapter.branch(self.branch_of(chapter)).is_some_and(|b| b.is_open())
    }

    /// Ветки перевода для выбора: id и подпись из названий команд.
    pub fn branch_choices(&self) -> Vec<(u64, String)> {
        if !self.has_multi() {
            return Vec::new();
        }
        self.data
            .branches
            .iter()
            .map(|b| {
                let teams: Vec<&str> = b.teams.iter().map(|t| t.name.as_str()).collect();
                let label: String = teams.join(", ").chars().take(60).collect();
                let label = if label.trim().is_empty() {
                    format!("Перевод {}", b.id)
                } else {
                    label
                };
                (b.id, label)
            })
            .collect()
    }

    /// Главы выбранной ветки от первой к последней.
    pub fn chapters_asc(&self) -> Vec<&Chapter> {
        let multi = self.has_multi();
        self.data
            .chapters
            .iter()
            .filter(|c| !multi || self.branch.is_none() || c.branches.iter().any(|b| b.branch_id == self.branch))
            .collect()
    }

    /// Главы в порядке показа.
    pub fn chapters(&self) -> Vec<&Chapter> {
        let mut list = self.chapters_asc();
        if self.newest_first {
            list.reverse();
        }
        list
    }

    pub fn chapter_at(&self, index: usize) -> Option<&Chapter> {
        self.chapters().get(index).copied()
    }

    /// Строки списка глав в порядке показа.
    pub fn chapter_rows(&self) -> Vec<ChapterRow<'_>> {
        self.chapters()
            .into_iter()
            .map(|chapter| {
                let branch = self.branch_of(chapter);
                let info = chapter.branch(branch);
                let key = chapter_key(chapter.id, branch);
                ChapterRow {
                    chapter,
                    branch,
                    info,
                    open: info.is_some_and(|b| b.is_open()),
                    opens_at: info
                        .and_then(|b| b.restricted_view.as_ref())
                        .and_then(|r| r.expired_at.as_deref()),
                    read: Read::of(self.progress.get(&key)),
                    download: self.downloads.get(&key),
                }
            })
            .collect()
    }

    /// С какой главы читать без закладки: начатая и не дочитанная, иначе первая
    /// непрочитанная после последней прочитанной, иначе первая открытая.
    pub fn continue_target(&self) -> Option<u64> {
        let chapters = self.chapters_asc();
        if let Some(c) = chapters
            .iter()
            .find(|c| self.is_open(c) && self.progress_of(c).is_some_and(|p| !p.finished && p.position > 0))
        {
            return Some(c.id);
        }
        let last_read = chapters
            .iter()
            .rposition(|c| self.progress_of(c).is_some_and(|p| p.finished));
        let from = last_read.map(|i| i + 1).unwrap_or(0);
        chapters[from.min(chapters.len())..]
            .iter()
            .find(|c| self.is_open(c))
            .or_else(|| chapters.iter().find(|c| self.is_open(c)))
            .map(|c| c.id)
    }

    /// Индекс главы в порядке показа по её id.
    pub fn index_of_chapter(&self, chapter_id: u64) -> Option<usize> {
        self.chapters().iter().position(|c| c.id == chapter_id)
    }

    /// Всё, что нужно читалке, чтобы открыть главу с этим индексом в порядке показа.
    pub fn reader_start(&self, core: &Core, index: usize) -> Option<ReaderStart> {
        let target = self.chapter_at(index)?;
        let chapters: Vec<Chapter> = self.chapters_asc().into_iter().cloned().collect();
        let start = chapters.iter().position(|c| c.id == target.id).unwrap_or(0);
        let branches: HashMap<u64, Option<u64>> = chapters.iter().map(|c| (c.id, self.branch_of(c))).collect();
        let local: HashMap<u64, PathBuf> = chapters
            .iter()
            .filter_map(|c| {
                let row = self.downloads.get(&chapter_key(c.id, branches[&c.id]))?;
                let dir = PathBuf::from(&row.path);
                library::chapter_complete(&dir).then_some((c.id, dir))
            })
            .collect();
        let _ = core.db.upsert_title(&title_row(self.site, &self.data.details));
        Some(ReaderStart {
            site: self.site,
            slug: self.slug.clone(),
            title_id: self.title_id(),
            title: self.data.details.short.display_name().to_string(),
            chapters,
            branches,
            local,
            index: start,
            offline: self.data.offline,
        })
    }

    /// Задания загрузчика для глав. Закрытые главы пропускаются, их число
    /// возвращается вторым.
    pub fn chapter_jobs(&self, chapters: &[&Chapter]) -> (Vec<(String, Job)>, usize) {
        let mut jobs = Vec::new();
        let mut locked = 0;
        for chapter in chapters {
            let branch = self.branch_of(chapter);
            if chapter.branch(branch).is_some_and(|b| b.is_open()) {
                jobs.push((chapter.title(), Job::chapter_for(self.site, chapter, branch)));
            } else {
                locked += 1;
            }
        }
        (jobs, locked)
    }

    /// План CBZ для манги: скачанные целиком главы выбранной ветки по томам и номерам.
    pub fn export_plan(&self) -> BTreeMap<String, Vec<ExportChapter>> {
        if self.site.is_ranobe() {
            return BTreeMap::new();
        }
        let mut by_volume: BTreeMap<String, Vec<(f32, ExportChapter)>> = BTreeMap::new();
        for chapter in self.chapters_asc() {
            let Some(row) = self.downloads.get(&self.chapter_key_of(chapter)) else {
                continue;
            };
            let dir = PathBuf::from(&row.path);
            if !library::chapter_complete(&dir) {
                continue;
            }
            by_volume.entry(chapter.volume.clone()).or_default().push((
                chapter.number_f32(),
                ExportChapter {
                    dir,
                    volume: chapter.volume.clone(),
                    number: chapter.number.clone(),
                },
            ));
        }
        by_volume
            .into_iter()
            .map(|(volume, mut chapters)| {
                chapters.sort_by(|a, b| a.0.total_cmp(&b.0));
                (volume, chapters.into_iter().map(|(_, c)| c).collect())
            })
            .collect()
    }

    /// Сколько глав выбранной ветки войдёт в EPUB: скачанные целиком главы ранобэ.
    /// Для манги и аниме всегда нуль, у них свой экспорт.
    pub fn epub_chapters(&self) -> usize {
        if !self.site.is_ranobe() {
            return 0;
        }
        self.chapters_asc()
            .into_iter()
            .filter_map(|chapter| self.downloads.get(&self.chapter_key_of(chapter)))
            .filter(|row| row.state == DownloadState::Done && library::chapter_complete(Path::new(&row.path)))
            .count()
    }

    /// Собирает EPUB из скачанных глав выбранной ветки, как CBZ из `export_plan`.
    /// Пишет на диск синхронно: вызывать вне потока интерфейса.
    pub fn export_epub(&self, core: &Core, out: &Path) -> anyhow::Result<crate::epub::ExportReport> {
        anyhow::ensure!(self.site.is_ranobe(), "EPUB собирается только из ранобэ");
        crate::epub::export_downloaded_branch(&core.db, &core.library, &self.slug, self.branch, out)
    }

    /// Глава по id перевода из закладки и ветка этого перевода.
    pub fn find_chapter(&self, item_id: u64) -> Option<(&Chapter, Option<u64>)> {
        self.data
            .chapters
            .iter()
            .find_map(|c| match c.branches.iter().find(|b| b.id == item_id) {
                Some(b) => Some((c, b.branch_id)),
                None => (c.id == item_id).then_some((c, None)),
            })
    }

    // --- Серии ---

    /// Серии в порядке показа.
    pub fn episodes_shown(&self) -> Vec<&Episode> {
        let mut list: Vec<&Episode> = self.data.episodes.iter().collect();
        if self.newest_first {
            list.reverse();
        }
        list
    }

    pub fn episode_at(&self, index: usize) -> Option<&Episode> {
        self.episodes_shown().get(index).copied()
    }

    pub fn episode_rows(&self) -> Vec<EpisodeRow<'_>> {
        self.episodes_shown()
            .into_iter()
            .map(|episode| {
                let key = episode_key(episode.id);
                EpisodeRow {
                    episode,
                    read: Read::of(self.progress.get(&key)),
                    download: self.downloads.get(&key),
                }
            })
            .collect()
    }

    /// Запоминает серию с плеерами. Команды для выбора берутся из первой
    /// загруженной серии: у какой есть собственный плеер.
    pub fn add_episode(&mut self, details: EpisodeDetails) {
        if self.teams.is_empty() {
            let mut teams: Vec<Team> = details
                .players
                .iter()
                .filter(|p| p.kind() == PlayerKind::Animelib)
                .filter_map(|p| {
                    Some(Team {
                        id: p.team.as_ref()?.id,
                        name: p.team_name().to_string(),
                        translation: p
                            .translation_type
                            .as_ref()
                            .map(|t| t.label.to_lowercase())
                            .unwrap_or_default(),
                    })
                })
                .collect();
            teams.dedup_by(|a, b| a.id == b.id);
            if self.team.is_none() {
                self.team = teams.first().map(|t| t.id);
            }
            self.teams = teams;
        }
        self.episodes.insert(details.id, details);
    }

    /// Плеер AnimeLib выбранной команды, иначе любой плеер AnimeLib.
    pub fn own_player<'a>(&self, details: &'a EpisodeDetails) -> Option<&'a Player> {
        let own: Vec<&Player> = details
            .players
            .iter()
            .filter(|p| p.kind() == PlayerKind::Animelib)
            .collect();
        own.iter()
            .find(|p| p.team.as_ref().map(|t| t.id) == self.team)
            .or(own.first())
            .copied()
    }

    /// Плеер Kodik выбранной команды, иначе любой.
    pub fn kodik_player<'a>(&self, details: &'a EpisodeDetails) -> Option<&'a Player> {
        details
            .players
            .iter()
            .find(|p| p.kind() == PlayerKind::Kodik && p.team.as_ref().map(|t| t.id) == self.team)
            .or_else(|| details.players.iter().find(|p| p.kind() == PlayerKind::Kodik))
    }

    /// С какой секунды продолжить серию. Досмотренную открываем с начала.
    pub fn resume_at(&self, episode_id: u64) -> Option<u64> {
        self.progress
            .get(&episode_key(episode_id))
            .filter(|p| !p.finished)
            .map(|p| p.position)
    }

    /// Отмечает серию начатой, не затирая уже записанный прогресс.
    pub fn mark_started(&mut self, core: &Core, episode_id: u64) {
        let key = episode_key(episode_id);
        if self.progress.contains_key(&key) {
            return;
        }
        self.save_progress(
            core,
            key,
            Progress {
                position: 0,
                total: 0,
                finished: false,
            },
        );
    }

    /// Слежение за плеером: куда писать позицию и что отправить на сайт.
    pub fn track(&self, core: &Core, episode: &Episode, player: Option<&Player>) -> Track {
        Track {
            db: core.db.clone(),
            sync: core.sync.clone(),
            site: self.site,
            slug: self.slug.clone(),
            key: episode_key(episode.id),
            anime_id: self.title_id(),
            episode_id: episode.id,
            item_number: episode.item_number,
            player_id: player.map(|p| p.id),
            choice: player.and_then(Player::choice),
            skips: player
                .map(|p| {
                    p.timecode
                        .iter()
                        .filter(|t| core.config.auto_skip.iter().any(|k| k == &t.kind))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    /// Плеер, которым скачана серия, если её скачивали.
    pub fn downloaded_player(&self, episode_id: u64) -> Option<(PathBuf, u64)> {
        let row = self.downloads.get(&episode_key(episode_id))?;
        if row.state != DownloadState::Done {
            return None;
        }
        let player_id = match serde_json::from_str::<Job>(&row.job) {
            Ok(Job::Episode { player_id, .. }) => player_id,
            _ => return None,
        };
        Some((PathBuf::from(&row.path), player_id))
    }

    // --- Прогресс и отметки ---

    fn save_progress(&mut self, core: &Core, key: String, p: Progress) {
        let _ = core.db.save_progress(self.site, &self.slug, &key, p);
        self.progress.insert(key, p);
    }

    /// Ставит или снимает отметку «прочитано» у строки списка. На сайт уходит
    /// только «прочитано»: снять отметку там нельзя. Если для отметки серии нужны
    /// плееры, а их ещё нет, возвращает id серии: её надо загрузить и позвать
    /// `push_view_mark` ещё раз.
    pub fn mark_read(&mut self, core: &Core, index: usize, finished: bool) -> Option<u64> {
        let key = if self.site.is_anime() {
            episode_key(self.episode_at(index)?.id)
        } else {
            self.chapter_key_of(self.chapter_at(index)?)
        };
        if !finished {
            let _ = core.db.clear_progress(self.site, &self.slug, &key);
            self.progress.remove(&key);
            return None;
        }
        self.save_progress(
            core,
            key,
            Progress {
                position: 0,
                total: 0,
                finished: true,
            },
        );
        self.push_view_mark(core, index)
    }

    /// Отправляет на сайт отметку о прочтении строки списка. Возвращает id серии,
    /// если для отметки не хватает её плееров.
    pub fn push_view_mark(&self, core: &Core, index: usize) -> Option<u64> {
        if self.site.is_anime() {
            let episode = self.episode_at(index)?;
            let Some(details) = self.episodes.get(&episode.id) else {
                return (!self.data.offline).then_some(episode.id);
            };
            let player = self
                .own_player(details)
                .or_else(|| {
                    details
                        .players
                        .iter()
                        .find(|p| p.team.as_ref().map(|t| t.id) == self.team)
                })
                .or_else(|| details.players.first())?;
            core.sync.push(Mark::EpisodeViewed {
                anime_id: self.title_id(),
                player_id: player.id,
            });
            return None;
        }
        let chapter = self.chapter_at(index)?;
        let chapter_id = chapter.branch(self.branch_of(chapter)).map_or(chapter.id, |b| b.id);
        core.sync.push(Mark::ChapterViewed {
            site: self.site,
            title_id: self.title_id(),
            chapter_id,
        });
        None
    }

    // --- Закладка ---

    /// Пришёл ответ о закладке при открытии страницы. Тайтл в закладках – значит,
    /// и в библиотеке на устройстве, чтобы открываться без сети. Флаг, поставленный
    /// без входа, не снимается.
    pub fn bookmark_loaded(&mut self, core: &Core, bookmark: Option<Bookmark>) {
        if bookmark.is_some() {
            self.set_local_library(core, true);
        }
        self.bookmark = bookmark;
        self.bookmark_known = true;
    }

    /// Закладку поменяли с этой страницы.
    pub fn bookmark_saved(&mut self, core: &Core, bookmark: Option<Bookmark>) {
        self.set_local_library(core, bookmark.is_some());
        self.bookmark = bookmark;
        self.bookmark_known = true;
    }

    /// Переключает флаг «в библиотеке» на устройстве. Возвращает новое значение.
    pub fn toggle_local_library(&mut self, core: &Core) -> anyhow::Result<bool> {
        core.db.upsert_title(&title_row(self.site, &self.data.details))?;
        let value = !self.in_library;
        core.db.set_in_library(self.site, &self.slug, value)?;
        self.in_library = value;
        Ok(value)
    }

    fn set_local_library(&mut self, core: &Core, value: bool) {
        let _ = core.db.upsert_title(&title_row(self.site, &self.data.details));
        if core.db.set_in_library(self.site, &self.slug, value).is_ok() {
            self.in_library = value;
        }
    }

    /// Куда ведёт «Продолжить» по закладке. Место из закладки уточняется своим:
    /// если главу здесь уже дочитали, открывается следующая, а начатая
    /// продолжается со своей страницы. Подпись кнопки и переход берутся отсюда же,
    /// чтобы кнопка не обещала одно, а открывала другое.
    pub fn resume(&self) -> Option<Resume> {
        let bookmark = self.bookmark.as_ref()?;
        let item_id = bookmark.item_id?;
        let progress = bookmark.progress.as_deref().unwrap_or_default();
        if self.site.is_anime() {
            let episode = self.data.episodes.iter().find(|e| e.id == item_id)?;
            let local = self.progress.get(&episode_key(episode.id));
            let secs = match local {
                Some(p) if !p.finished && p.position > 0 => Some(p.position),
                Some(_) => None,
                None => parse_timecode(progress).filter(|s| *s > 0),
            };
            return Some(Resume::Episode {
                episode_id: episode.id,
                secs,
                team: bookmark.meta.team,
            });
        }
        let (chapter, bookmark_branch) = self.find_chapter(item_id)?;
        // Ветку закладки берём, только если у тайтла выбор веток, как в списке глав.
        let branch = if self.branch.is_some() && bookmark_branch.is_some() {
            bookmark_branch
        } else {
            self.branch_of(chapter)
        };
        let resume = |chapter_id, page, from_bookmark| Resume::Chapter {
            chapter_id,
            branch,
            page,
            from_bookmark,
        };
        match self.progress.get(&chapter_key(chapter.id, branch)) {
            Some(p) if p.finished => {
                let list = self.chapters_asc();
                let at = list.iter().position(|c| c.id == chapter.id)?;
                let next = list[at + 1..].iter().find(|c| self.is_open(c))?;
                Some(resume(next.id, None, false))
            }
            Some(p) if p.position > 0 => {
                let page = if self.site.is_ranobe() {
                    p.position
                } else {
                    p.position + 1
                };
                Some(resume(chapter.id, Some(page), false))
            }
            _ => {
                let page = if self.site.is_ranobe() {
                    libsocial::ranobe::paragraph_from_progress(progress).map(u64::from)
                } else {
                    progress.parse::<u64>().ok().filter(|p| *p > 1)
                };
                Some(resume(chapter.id, page, true))
            }
        }
    }

    /// Готовит переход по «Продолжить»: переключает ветку и команду, а место из
    /// закладки записывает как своё, чтобы читалка или плеер начали с него.
    /// Возвращает индекс главы или серии в порядке показа.
    pub fn prepare_resume(&mut self, core: &Core, resume: &Resume) -> Option<usize> {
        match *resume {
            Resume::Chapter {
                chapter_id,
                branch,
                page,
                from_bookmark,
            } => {
                // Глава из другой ветки перевода: переключаемся на неё, как сайт.
                if branch.is_some() && self.branch.is_some() && self.branch != branch {
                    self.branch = branch;
                }
                let index = self.index_of_chapter(chapter_id)?;
                if from_bookmark && let Some(page) = page {
                    let key = self.chapter_key_of(self.chapter_at(index)?);
                    self.save_progress(
                        core,
                        key,
                        Progress {
                            position: if self.site.is_ranobe() { page } else { page - 1 },
                            total: 0,
                            finished: false,
                        },
                    );
                }
                Some(index)
            }
            Resume::Episode { episode_id, secs, team } => {
                if let Some(team) = team
                    && self.teams.iter().any(|t| t.id == team)
                {
                    self.team = Some(team);
                }
                let key = episode_key(episode_id);
                if let Some(secs) = secs
                    && !self.progress.contains_key(&key)
                {
                    self.save_progress(
                        core,
                        key,
                        Progress {
                            position: secs,
                            total: 0,
                            finished: false,
                        },
                    );
                }
                self.episodes_shown().iter().position(|e| e.id == episode_id)
            }
        }
    }
}

/// Кладёт тайтл в папку на сайте или, с `folder: None`, убирает из закладок.
pub async fn set_folder(
    core: &Core,
    site: Site,
    slug: &str,
    folder: Option<u64>,
    current: Option<u64>,
) -> libsocial::Result<Option<Bookmark>> {
    match (folder, current) {
        (Some(folder), _) => core.client.set_bookmark(site, slug, folder, None).await.map(Some),
        (None, Some(id)) => core.client.delete_bookmark(site, id).await.map(|()| None),
        (None, None) => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::db::DownloadRow;

    fn temp_dir(name: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::SeqCst);
        std::env::temp_dir().join(format!("polka-title-{name}-{}-{n}", std::process::id()))
    }

    /// Главы 1–4 в одной ветке, у каждой перевод с id `100 + номер`. Третья закрыта.
    fn manga() -> TitleData {
        let chapter = |n: u64, open: bool| {
            json!({
                "id": n, "volume": "1", "number": n.to_string(), "item_number": n,
                "branches": [{"id": 100 + n, "branch_id": null, "teams": [],
                              "restricted_view": {"is_open": open}}],
            })
        };
        TitleData {
            details: serde_json::from_value(json!({"id": 7, "name": "X", "slug_url": "7--x"})).unwrap(),
            chapters: serde_json::from_value(json!([
                chapter(1, true),
                chapter(2, true),
                chapter(3, false),
                chapter(4, true)
            ]))
            .unwrap(),
            branches: Vec::new(),
            episodes: Vec::new(),
            offline: false,
        }
    }

    fn page(core: &Core) -> TitlePage {
        TitlePage::new(core, Site::MangaLib, "7--x".into(), manga())
    }

    #[tokio::test]
    async fn own_rating_is_estimated_and_restored() {
        let dir = temp_dir("rating");
        let core = Core::for_tests(&dir, "http://127.0.0.1:9/api");
        let mut p = page(&core);
        // Нет рейтинга вовсе, первая оценка.
        assert!(p.rate(12));
        assert_eq!((p.rating().votes, p.rating().user, p.rating().average), (1, 10, 10.0));
        // Пока запрос в пути, вторая оценка не начинается.
        assert!(!p.rate(5));
        p.rating_failed();
        assert!(p.data.details.short.rating.is_none());

        p.data.details.short.rating =
            Some(serde_json::from_value(json!({"average": 8.0, "votes": 4, "user": 0, "votesFormated": "4"})).unwrap());
        assert!(p.rate(10));
        let r = p.rating();
        assert_eq!((r.votes, r.user, r.average_formatted.as_deref()), (5, 10, Some("8.4")));
        assert!(r.votes_formatted.is_none());
        // Сервер ответил без подписей.
        p.rating_saved(serde_json::from_value(json!({"average": "8.4", "votes": 5, "user": 10})).unwrap());
        assert_eq!(p.rating().average_formatted.as_deref(), Some("8.4"));
        // Та же оценка – запроса нет.
        assert!(!p.rate(10));
        // Сменить оценку: число оценок то же, его подпись остаётся.
        p.data.details.short.rating.as_mut().unwrap().votes_formatted = Some("5".into());
        assert!(p.rate(5));
        assert_eq!(
            (
                p.rating().votes,
                p.rating().average_formatted.as_deref(),
                p.rating().votes_formatted.as_deref()
            ),
            (5, Some("7.4"), Some("5"))
        );
        p.rating_saved(serde_json::from_value(json!({"average": 7.4, "votes": 5, "user": 5})).unwrap());
        assert_eq!(p.rating().votes_formatted.as_deref(), Some("5"));
        // Снять.
        assert!(p.rate(0));
        assert_eq!(
            (
                p.rating().votes,
                p.rating().user,
                p.rating().average_formatted.as_deref()
            ),
            (4, 0, Some("8.0"))
        );
        p.rating_failed();
        assert_eq!(p.rating().user, 5);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn bookmark(item_id: u64, progress: &str) -> Bookmark {
        serde_json::from_value(json!({"id": 1, "status": 1, "item_id": item_id, "progress": progress})).unwrap()
    }

    fn finish(core: &Core, p: &mut TitlePage, chapter: u64) {
        p.save_progress(
            core,
            chapter_key(chapter, None),
            Progress {
                position: 0,
                total: 10,
                finished: true,
            },
        );
    }

    #[tokio::test]
    async fn continue_skips_read_and_locked() {
        let dir = temp_dir("continue");
        let core = Core::for_tests(&dir, "http://127.0.0.1:9/api");
        let mut p = page(&core);
        assert_eq!(p.continue_target(), Some(1));
        finish(&core, &mut p, 2);
        // После второй идёт закрытая третья: читать предлагаем четвёртую.
        assert_eq!(p.continue_target(), Some(4));
        let chapters = p.chapters();
        let (jobs, locked) = p.chapter_jobs(&chapters);
        assert_eq!((jobs.len(), locked), (3, 1));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn resume_from_bookmark() {
        let dir = temp_dir("resume");
        let core = Core::for_tests(&dir, "http://127.0.0.1:9/api");
        let mut p = page(&core);
        assert_eq!(p.resume(), None);

        // Своего места нет: страница из закладки.
        p.bookmark = Some(bookmark(102, "5"));
        let r = p.resume().unwrap();
        assert_eq!(
            r,
            Resume::Chapter {
                chapter_id: 2,
                branch: None,
                page: Some(5),
                from_bookmark: true,
            }
        );
        // Переход записывает место из закладки как своё, и читалка начнёт с него.
        let index = p.prepare_resume(&core, &r).unwrap();
        assert_eq!(p.chapter_at(index).unwrap().id, 2);
        assert_eq!(
            core.db
                .progress(Site::MangaLib, "7--x", "c2-b0")
                .unwrap()
                .unwrap()
                .position,
            4
        );

        // Своё место важнее закладки.
        p.save_progress(
            &core,
            chapter_key(2, None),
            Progress {
                position: 7,
                total: 10,
                finished: false,
            },
        );
        assert!(matches!(
            p.resume(),
            Some(Resume::Chapter {
                page: Some(8),
                from_bookmark: false,
                ..
            })
        ));

        // Главу уже дочитали здесь: следующая открытая, через закрытую третью.
        finish(&core, &mut p, 2);
        assert!(matches!(
            p.resume(),
            Some(Resume::Chapter {
                chapter_id: 4,
                page: None,
                ..
            })
        ));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn ranobe_resumes_at_same_paragraph_from_bookmark_and_disk() {
        let dir = temp_dir("ranobe-resume");
        let core = Core::for_tests(&dir, "http://127.0.0.1:9/api");
        let mut page = TitlePage::new(&core, Site::RanobeLib, "7--x".into(), manga());
        page.bookmark = Some(bookmark(102, " 3 "));
        let resume = page.resume().unwrap();
        let index = page.prepare_resume(&core, &resume).unwrap();
        let start = page.reader_start(&core, index).unwrap();
        let mut reader = crate::ranobe::RanobeSession::new(start).unwrap();
        assert_eq!(reader.open_chapter(&core).1, Some(3));
        assert!(matches!(
            page.resume(),
            Some(Resume::Chapter {
                page: Some(3),
                from_bookmark: false,
                ..
            })
        ));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn read_mark_goes_to_site_with_branch_id() {
        let dir = temp_dir("mark");
        let core = Core::for_tests(&dir, "http://127.0.0.1:9/api");
        let mut p = page(&core);
        p.newest_first = false;
        assert_eq!(p.mark_read(&core, 1, true), None);
        let marks = core.db.pending_marks(10).unwrap();
        assert_eq!(marks.len(), 1);
        assert!(marks[0].1.contains("\"chapter_id\":102"), "{marks:?}");
        // Снятие отметки на сайт не уходит.
        assert_eq!(p.mark_read(&core, 1, false), None);
        assert_eq!(core.db.pending_marks(10).unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn anime_mark_needs_players() {
        let dir = temp_dir("anime");
        let core = Core::for_tests(&dir, "http://127.0.0.1:9/api");
        let data = TitleData {
            details: serde_json::from_value(json!({"id": 9, "name": "A", "slug_url": "9--a"})).unwrap(),
            chapters: Vec::new(),
            branches: Vec::new(),
            episodes: serde_json::from_value(json!([{"id": 41, "number": "1", "season": "1"}])).unwrap(),
            offline: false,
        };
        let mut p = TitlePage::new(&core, Site::AnimeLib, "9--a".into(), data);
        // Плееров серии ещё нет: страница должна их загрузить.
        assert_eq!(p.mark_read(&core, 0, true), Some(41));
        p.add_episode(
            serde_json::from_value(json!({"id": 41, "number": "1", "players": [
                {"id": 5, "player": "Animelib", "team": {"id": 3, "name": "Команда"},
                 "translation_type": {"id": 2, "label": "Озвучка"}}
            ]}))
            .unwrap(),
        );
        assert_eq!(p.team, Some(3));
        assert_eq!(p.push_view_mark(&core, 0), None);
        let marks = core.db.pending_marks(10).unwrap();
        assert!(marks.iter().any(|(_, m, _)| m.contains("\"player_id\":5")), "{marks:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn offline_fallback_for_forbidden_rejection() {
        for (status, allowed) in [(403u16, true), (422, false)] {
            let error = libsocial::Error::Rejected {
                status: status.try_into().unwrap(),
                message: "Отказ".into(),
            };
            assert_eq!(allows_offline(&error), allowed);
        }
    }

    #[tokio::test]
    async fn epub_follows_selected_branch() {
        let dir = temp_dir("epub-branch");
        let core = Core::for_tests(&dir, "http://127.0.0.1:9/api");
        let site = Site::RanobeLib;
        let chapter = |n: u64| {
            json!({
                "id": n, "volume": "1", "number": n.to_string(), "item_number": n,
                "branches": [
                    {"id": 100 + n, "branch_id": 5, "teams": [], "restricted_view": {"is_open": true}},
                    {"id": 200 + n, "branch_id": 9, "teams": [], "restricted_view": {"is_open": true}}
                ],
            })
        };
        let branch = |id| Branch {
            id,
            name: None,
            teams: Vec::new(),
            notify: false,
            translation_quality_rating: None,
        };
        let data = TitleData {
            details: serde_json::from_value(json!({"id": 7, "name": "X", "slug_url": "7--x"})).unwrap(),
            chapters: serde_json::from_value(json!([chapter(1), chapter(2)])).unwrap(),
            branches: vec![branch(5), branch(9)],
            episodes: Vec::new(),
            offline: false,
        };
        let mut page = TitlePage::new(&core, site, "7--x".into(), data);
        assert_eq!(page.branch, Some(5));
        core.db.upsert_title(&title_row(site, &page.data.details)).unwrap();
        // Первая глава скачана в обеих ветках, вторая только в ветке 9.
        for (index, branch) in [(0, 5), (0, 9), (1, 9)] {
            let chapter = &page.data.chapters[index];
            let job = Job::chapter_for(site, chapter, Some(branch));
            let path = core.library.job_path(site, "7--x", &job);
            std::fs::create_dir_all(&path).unwrap();
            let item = chapter.branch(Some(branch)).unwrap().id;
            let text = json!({"id": item, "volume": "1", "number": chapter.number, "content": "<p>текст</p>"});
            std::fs::write(path.join(library::CHAPTER_MARKER), text.to_string()).unwrap();
            let row = DownloadRow {
                site,
                slug: "7--x".into(),
                item: job.item_key(),
                label: chapter.title(),
                sort: job.sort(),
                state: DownloadState::Queued,
                done: 0,
                total: 0,
                error: None,
                path: path.to_string_lossy().into_owned(),
                job: serde_json::to_string(&job).unwrap(),
            };
            core.db.enqueue(&row).unwrap();
            core.db
                .set_state(site, "7--x", &row.item, DownloadState::Done, None)
                .unwrap();
        }
        page.refresh_local(&core);
        assert!(page.export_plan().is_empty());
        assert_eq!(page.epub_chapters(), 1);
        let out = dir.join("book.epub");
        let report = page.export_epub(&core, &out).unwrap();
        assert_eq!((report.chapters, report.branch), (1, Some(5)));
        page.branch = Some(9);
        assert_eq!(page.epub_chapters(), 2);
        let report = page.export_epub(&core, &out).unwrap();
        assert_eq!((report.chapters, report.branch), (2, Some(9)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn offline_ranobe_preserves_order_and_downloaded_translations() {
        let dir = temp_dir("offline-ranobe");
        let core = Core::for_tests(&dir, "http://127.0.0.1:9/api");
        let site = Site::RanobeLib;
        let slug = "7--x";
        let mut data = manga();
        data.chapters[0].branches[0].branch_id = Some(5);
        data.chapters[0].item_number = Some(4);
        let page = TitlePage::new(&core, site, slug.into(), data);
        let (jobs, locked) =
            page.chapter_jobs(&[&page.data.chapters[0], &page.data.chapters[1], &page.data.chapters[2]]);
        assert_eq!((jobs.len(), locked), (2, 1));
        core.db.upsert_title(&title_row(site, &page.data.details)).unwrap();
        let mut extra = page.data.chapters[0].clone();
        extra.branches[0].id = 201;
        extra.branches[0].branch_id = Some(9);
        let extra_job = Job::chapter_for(site, &extra, Some(9));
        for (label, job) in jobs.into_iter().chain([(extra.title(), extra_job)]) {
            let item = job.item_key();
            let json = serde_json::to_value(&job).unwrap();
            assert_eq!(json["kind"], "ranobechapter");
            core.db
                .enqueue(&DownloadRow {
                    site,
                    slug: slug.into(),
                    item: item.clone(),
                    label,
                    sort: job.sort(),
                    state: DownloadState::Queued,
                    done: 0,
                    total: 0,
                    error: None,
                    path: core.library.job_path(site, slug, &job).to_string_lossy().into_owned(),
                    job: json.to_string(),
                })
                .unwrap();
            core.db.set_state(site, slug, &item, DownloadState::Done, None).unwrap();
        }
        let local = offline(&core, site, slug).unwrap();
        assert_eq!(
            local.chapters.iter().map(|c| (c.id, c.item_number)).collect::<Vec<_>>(),
            [(2, Some(2)), (1, Some(4))]
        );
        assert_eq!(local.chapters[1].branch(Some(9)).unwrap().id, 201);
        assert_eq!(local.chapters[1].branches_count, 2);
        assert_eq!(local.branches.iter().map(|b| b.id).collect::<Vec<_>>(), [5, 9]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn offline_title_from_downloads() {
        let dir = temp_dir("offline");
        let core = Core::for_tests(&dir, "http://127.0.0.1:9/api");
        let data = manga();
        core.db.upsert_title(&title_row(Site::MangaLib, &data.details)).unwrap();
        let job = Job::chapter(&data.chapters[1], None);
        let row = DownloadRow {
            site: Site::MangaLib,
            slug: "7--x".into(),
            item: job.item_key(),
            label: "Глава 2".into(),
            sort: job.sort(),
            state: DownloadState::Queued,
            done: 0,
            total: 0,
            error: None,
            path: "/nowhere".into(),
            job: serde_json::to_string(&job).unwrap(),
        };
        core.db.enqueue(&row).unwrap();
        // Недокачанное без сети не показываем.
        assert!(offline(&core, Site::MangaLib, "7--x").unwrap().chapters.is_empty());
        core.db
            .set_state(Site::MangaLib, "7--x", &row.item, DownloadState::Done, None)
            .unwrap();
        let t = offline(&core, Site::MangaLib, "7--x").unwrap();
        assert!(t.offline);
        assert_eq!(t.chapters.len(), 1);
        // Отметка о прочтении без сети уйдёт с id перевода, а не главы из списка.
        assert_eq!(t.chapters[0].branches[0].id, 102);
        let _ = std::fs::remove_dir_all(dir);
    }
}
