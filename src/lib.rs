//! Reads kinds and counts from screenshots of the Blue Archive item list and
//! equipment list, and students' training from the student screen.
//!
//! Both lists share the cutting of cells from the grey list (`grid`), the screen
//! checks (`screen`), the counts (`quantity`) and the telling apart of icons
//! (`icon`, `catalog`); what is on each list and how it is ordered is decided
//! apart (`items`, `equipment`).

pub mod android;
pub mod app;
pub mod bounty;
pub mod broadcast;
pub mod campaign;
pub mod catalog;
pub mod commission;
pub mod credit;
pub mod cursor;
pub mod equipment;
pub mod export;
pub mod glyph;
pub mod gpu;
pub mod grid;
pub mod ground;
pub mod guide;
pub mod http_mcp;
pub mod icon;
pub mod items;
pub mod keep;
pub mod kinds;
pub mod ledger;
pub mod live;
pub mod mission;
mod order;
pub mod overlay;
pub mod plan;
pub mod price;
pub mod quantity;
pub mod runtime;
pub mod schedule;
pub mod screen;
pub mod scrimmage;
pub mod settings;
pub mod shop;
pub mod strategy;
pub mod strip;
pub mod student;
pub mod supply;
pub mod tally;
pub mod title;
pub mod ui;
pub mod update;
pub mod video;
pub mod view;
pub mod watch;
pub mod work;
mod embedded {
    include!(concat!(env!("OUT_DIR"), "/embedded.rs"));
}

/// Looks up a built-in data file by its path under `data/` using binary search.
fn embedded_file(path: &str) -> Option<&'static [u8]> {
    embedded::FILES
        .binary_search_by_key(&path, |(file, _)| *file)
        .ok()
        .map(|idx| embedded::FILES[idx].1)
}

/// The picture of the item or equipment icon `name` built into the program
/// (`data/schaledb/icons`, `data/schaledb/equipment-icons`, `data/extra/icons`,
/// `data/extra/equipment-icons`), or of a school's emblem
/// (`data/schaledb/school-icons`), with its media type.
pub fn icon(name: &str) -> Option<(&'static [u8], &'static str)> {
    [
        ("schaledb/icons/", ".webp", "image/webp"),
        ("schaledb/equipment-icons/", ".webp", "image/webp"),
        ("schaledb/school-icons/", ".png", "image/png"),
        ("extra/icons/", ".png", "image/png"),
        ("extra/equipment-icons/", ".png", "image/png"),
    ]
    .into_iter()
    .find_map(|(dir, ext, media)| {
        let path = format!("{dir}{name}{ext}");
        embedded_file(&path).map(|bytes| (bytes, media))
    })
}

use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

use image::{RgbImage, RgbaImage};
use serde::{Deserialize, Serialize};

use catalog::Catalog;
use quantity::Count;

/// One fully visible cell of a list, in reading order.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cell {
    /// SchaleDB id within the list, or `None` when the icon could not be told apart.
    pub id: Option<i64>,
    /// Count shown as "xN", or `None` when it could not be read.
    pub quantity: Option<Count>,
    /// An entry the user does not keep track of: the cell is read for the list
    /// order but is not to be shown or exported.
    pub ignored: bool,
    /// A time-limited entry wearing a remaining-time badge: the game does not
    /// place it in id order, so `gaps` cannot infer lacking entries around it.
    pub badged: bool,
}

/// The lists that are read. Their ids overlap: an id names an entry only
/// together with its list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum List {
    Items,
    Equipment,
}

/// An entry of the SchaleDB snapshot (`data/schaledb/items.json`,
/// `data/schaledb/equipment.json`), or of the items it lacks
/// (`data/extra/items.json`).
#[derive(Deserialize, Debug, Clone)]
pub struct Item {
    pub id: i64,
    pub name: String,
    pub icon: String,
    pub category: String,
    /// Equipment tier (1 to 10); 0 for items and for equipment without one.
    #[serde(default)]
    pub tier: u8,
    /// None for the items SchaleDB lacks.
    #[serde(default)]
    pub rarity: Option<icon::Rarity>,
}

/// What a frame shows that can be read.
#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    /// A list in its default order, cell by cell, and whether its start shows.
    List(List, Vec<Cell>, bool),
    /// The student screen: the student (`None` when the name could not be
    /// told) and the training shown.
    Student(Option<i64>, student::Training),
    /// A shop and its offers.
    Shop(shop::Seen),
}

/// A student of the SchaleDB snapshot (`data/schaledb/students.json`).
#[derive(Deserialize, Debug, Clone)]
pub struct StudentEntry {
    pub id: i64,
    pub name: String,
}

/// A student the snapshot lacked (`data/extra/students.json`), known by name
/// until SchaleDB lists them. Such a student takes an id of Aoi's own below
/// zero, which an export writes as no id; the list's n-th takes -n for good,
/// so a student stays in the list once SchaleDB lists them.
#[derive(Deserialize, Debug, Clone)]
struct ExtraStudent {
    name: String,
}

/// A currency of the SchaleDB snapshot (`data/schaledb/currency.json`), for
/// the shops' coins that are no item.
#[derive(Deserialize, Debug, Clone)]
struct Currency {
    name: String,
    icon: String,
}

/// One line of a tally, for the window.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Row {
    pub id: i64,
    pub name: String,
    /// The icon's name (see `icon`).
    pub icon: String,
    pub tier: Option<u8>,
    pub count: Count,
    /// None where unknown (see `Item::rarity`).
    pub rarity: Option<icon::Rarity>,
    /// Whether it is a student's eleph (神名文字).
    pub eleph: bool,
}

/// Backing store for data files under `data/` (either compiled-in static bytes or a directory).
#[derive(Clone)]
pub(crate) enum DataSource {
    Embedded,
    Dir(PathBuf),
}

impl DataSource {
    pub(crate) fn read(&self, path: &str) -> Result<Cow<'static, [u8]>, String> {
        match self {
            Self::Embedded => embedded_file(path)
                .map(Cow::Borrowed)
                .ok_or_else(|| format!("{path} is not built in")),
            Self::Dir(dir) => {
                let full = dir.join(path);
                std::fs::read(&full)
                    .map(Cow::Owned)
                    .map_err(|e| format!("{}: {e}", full.display()))
            }
        }
    }

    pub(crate) fn exists(&self, path: &str) -> bool {
        match self {
            Self::Embedded => embedded_file(path).is_some(),
            Self::Dir(dir) => dir.join(path).is_file(),
        }
    }
}

pub(crate) fn json_source<T: for<'de> Deserialize<'de>>(
    source: &DataSource,
    path: &str,
) -> Result<T, String> {
    serde_json::from_slice(&source.read(path)?).map_err(|e| format!("{path}: {e}"))
}

pub(crate) fn picture_source(source: &DataSource, path: &str) -> Result<RgbaImage, String> {
    image::load_from_memory(&source.read(path)?)
        .map(|i| i.to_rgba8())
        .map_err(|e| format!("{path}: {e}"))
}

fn decode_bank(
    source: &DataSource,
    picture: &str,
    index: &str,
) -> Result<glyph::bank::Bank, String> {
    let index_bytes = source.read(index)?;
    let index_str = std::str::from_utf8(&index_bytes).map_err(|e| format!("{index}: {e}"))?;
    let pic_bytes = source.read(picture)?;
    glyph::bank::Bank::decode(&pic_bytes, index_str).map_err(|e| format!("{picture}: {e}"))
}

pub struct Recognizer {
    source: DataSource,
    items: Catalog,
    /// The shops' goods (the items and the few the item list lacks), what
    /// tells them apart, and what the shops ask for them.
    shop_goods: Vec<Item>,
    goods: shop::Goods,
    prices: price::Prices,
    currency: Vec<Currency>,
    stages: work::Stages,
    /// What one student takes of each item (see `work::person_needs`).
    person_needs: HashMap<i64, u64>,
    /// The growth data training plans are counted with.
    planner: plan::Planner,
    /// The choice boxes that make up what a plan is short of.
    boxes: Vec<supply::ChoiceBox>,
    equipment: Catalog,
    /// The references of the lists' counts (see `quantity`), loaded on first list read.
    counts: OnceLock<glyph::Fonts>,
    /// Continuous-grayscale strip templates (`data/strip.*`), loaded on first shop or credit read.
    strips: OnceLock<strip::StripBank>,
    /// The sort buttons in the default order (`data/sort-default.png`), pre-normalized.
    sort_template: screen::PreparedSort,
    /// Each list's screen title (`data/title-*.png`), pre-normalized.
    list_kinds: [List; 2],
    /// Pre-normalized titles in order: `[Items, Equipment, Student]`.
    all_titles: [screen::PreparedTemplate; 3],
    students: Vec<(i64, String)>,
    /// The ids of Aoi's own whose students SchaleDB now lists, with SchaleDB's.
    renamed: Vec<(i64, i64)>,
    /// The student screen's selected 基本情報 tab, and the same tab while another is selected.
    student_tabs: (screen::PreparedTemplate, screen::PreparedTemplate),
    /// On-demand text glyph banks indexed in parallel with `screen::WIDTHS`.
    texts: [OnceLock<Texts>; screen::WIDTHS.len()],
}

/// The references of the texts read at a width (see `glyph::bank`), and the
/// text styles' among them as `Fonts` (materialized on demand).
struct Texts {
    glyphs: glyph::bank::Bank,
    fonts: OnceLock<glyph::Fonts>,
}

impl Texts {
    fn fonts(&self) -> &glyph::Fonts {
        self.fonts.get_or_init(|| self.glyphs.fonts())
    }
}

/// The students by id and name, and the ids of Aoi's own whose students
/// SchaleDB now lists, with SchaleDB's (see `join_students`).
type Students = (Vec<(i64, String)>, Vec<(i64, i64)>);

/// The students as the files list them (see `join_students`).
fn students(source: &DataSource) -> Result<Students, String> {
    let listed = json_source::<Vec<StudentEntry>>(source, "schaledb/students.json")?
        .into_iter()
        .map(|s| (s.id, s.name))
        .collect();
    let extra = json_source::<Vec<ExtraStudent>>(source, "extra/students.json")?;
    Ok(join_students(listed, extra.into_iter().map(|s| s.name)))
}

/// The students by id and name: SchaleDB's (`listed`), then those of the
/// `extra` list it lacks under ids of Aoi's own (see `ExtraStudent`); and each
/// id of Aoi's own whose student SchaleDB lists, with SchaleDB's id.
fn join_students(
    mut listed: Vec<(i64, String)>,
    extra: impl IntoIterator<Item = String>,
) -> Students {
    let (mut own, mut renamed) = (Vec::new(), Vec::new());
    for (n, name) in (1..).zip(extra) {
        match listed.iter().find(|(_, listed)| *listed == name) {
            Some(&(id, _)) => renamed.push((-n, id)),
            None => own.push((-n, name)),
        }
    }
    listed.extend(own);
    (listed, renamed)
}

/// The students (see `Recognizer::students`) as the files under `data` list them.
pub fn student_names(data: &Path) -> Result<Vec<(i64, String)>, String> {
    students(&DataSource::Dir(data.to_path_buf())).map(|(names, _)| names)
}

impl Recognizer {
    /// Loads the files under `data` (the crate's `data` directory): the SchaleDB
    /// snapshot (`schaledb`), the items and students it lacks (`extra`, icons
    /// cut from screenshots), the count references and the screen templates.
    pub fn load(data: &Path) -> Result<Self, String> {
        Self::build(DataSource::Dir(data.to_path_buf()))
    }

    /// The same data, built into the program.
    pub fn embedded() -> Result<Self, String> {
        Self::build(DataSource::Embedded)
    }

    fn build(source: DataSource) -> Result<Self, String> {
        // Verify required glyph bank assets exist without eagerly decoding all 4 resolutions.
        for width in screen::WIDTHS {
            let (pic, idx) = glyph::bank::files(width);
            if !source.exists(&pic) {
                return Err(format!("{pic} is missing"));
            }
            if !source.exists(&idx) {
                return Err(format!("{idx} is missing"));
            }
        }
        for path in [
            glyph::bank::COUNTS.0,
            glyph::bank::COUNTS.1,
            "strip.png",
            "strip.json",
        ] {
            if !source.exists(path) {
                return Err(format!("{path} is missing"));
            }
        }

        let template = |path: &str| {
            picture_source(&source, path).map(|p| image::DynamicImage::from(p).to_rgb8())
        };
        let planner = plan::Planner {
            growth: json_source(&source, "schaledb/growth.json")?,
            growers: json_source(&source, "schaledb/students.json")?,
            pieces: json_source(&source, "schaledb/equipment.json")?,
        };
        let terms: BTreeMap<String, price::Terms> =
            serde_yaml::from_slice(&source.read("shops.yaml")?)
                .map_err(|e| format!("shops.yaml: {e}"))?;
        let (items, shop_goods, goods) = items::catalog_and_goods(&source, |name| {
            terms
                .values()
                .flat_map(|t| &t.goods)
                .any(|rule| rule.item == name)
        })?;
        // The goods the item list lacks, as the shops' terms see them.
        let mut priced: Vec<price::Good> = json_source(&source, "schaledb/items.json")?;
        priced.extend(
            shop_goods
                .iter()
                .filter(|g| g.id >= shop::EQUIPMENT_GOODS)
                .map(|g| price::Good {
                    id: g.id,
                    name: g.name.clone(),
                    category: g.category.clone(),
                    subcategory: None,
                    rarity: g.rarity.map_or_default(|r| format!("{r:?}")),
                }),
        );
        let (students, renamed) = students(&source)?;
        let equipment = equipment::catalog(&source)?;
        Ok(Self {
            person_needs: work::person_needs(&planner.growers, &planner.growth),
            planner,
            items,
            shop_goods,
            goods,
            prices: price::Prices::new(
                terms,
                priced,
                &json_source::<Vec<price::Student>>(&source, "schaledb/students.json")?,
            ),
            currency: json_source(&source, "schaledb/currency.json")?,
            stages: json_source(&source, "schaledb/stages.json")?,
            boxes: json_source(&source, "schaledb/boxes.json")?,
            equipment,
            counts: OnceLock::new(),
            strips: OnceLock::new(),
            sort_template: screen::PreparedSort::new(&template("sort-default.png")?),
            list_kinds: [List::Items, List::Equipment],
            all_titles: [
                screen::PreparedTemplate::new(&template("title-items.png")?),
                screen::PreparedTemplate::new(&template("title-equipment.png")?),
                screen::PreparedTemplate::new(&template("title-students.png")?),
            ],
            students,
            renamed,
            student_tabs: (
                screen::PreparedTemplate::new(&template("student-tab.png")?),
                screen::PreparedTemplate::new(&template("student-tab-other.png")?),
            ),
            texts: std::array::from_fn(|_| OnceLock::new()),
            source,
        })
    }

    /// Loads (once) and returns the text references for width `width`.
    fn texts_for_width(&self, width: u32) -> &Texts {
        let idx = screen::WIDTHS.iter().position(|&w| w == width).unwrap_or(0);
        let target_width = screen::WIDTHS[idx];
        self.texts[idx].get_or_init(|| {
            let (picture, index) = glyph::bank::files(target_width);
            let glyphs =
                decode_bank(&self.source, &picture, &index).expect("verified glyph bank decodes");
            Texts {
                glyphs,
                fonts: OnceLock::new(),
            }
        })
    }

    /// Loads (once) and returns the list count references.
    fn counts(&self) -> &glyph::Fonts {
        self.counts.get_or_init(|| {
            decode_bank(&self.source, glyph::bank::COUNTS.0, glyph::bank::COUNTS.1)
                .expect("verified counts bank decodes")
                .fonts()
        })
    }

    /// Loads (once) and returns the continuous-grayscale strip templates for shops and credits.
    fn strips(&self) -> &strip::StripBank {
        self.strips.get_or_init(|| {
            let pic = self.source.read("strip.png").expect("verified strip.png");
            let idx = self.source.read("strip.json").expect("verified strip.json");
            let idx_str = std::str::from_utf8(&idx).expect("strip.json is UTF-8");
            strip::StripBank::decode(&pic, idx_str).expect("verified strip bank decodes")
        })
    }

    /// The references to read `image` with: those of the width nearest to the
    /// one it draws the game's parts at.
    fn texts(&self, image: &RgbImage) -> &Texts {
        let width = screen::width_read_at(screen::drawn_width(image));
        self.texts_for_width(width)
    }

    /// What tiered skill material or oopart `entry` is, as the shops' terms tell.
    fn kind(&self, entry: &Item) -> Option<kinds::Kind> {
        [
            ("戦術教育BD", kinds::Kind::Bd),
            ("技術ノート", kinds::Kind::Note),
            ("オーパーツ", kinds::Kind::Oopart),
        ]
        .into_iter()
        .find_map(|(name, kind)| self.prices.is_kind(entry.id, name).then_some(kind))
    }
}

/// Heap memory breakdown of a `Recognizer` instance, in bytes.
#[derive(Debug, Clone, Copy, Default)]
pub struct MemoryStats {
    pub items_matcher: usize,
    pub goods_matcher: usize,
    pub equipment_matcher: usize,
    pub shared_templates: usize,
    pub catalog_caches: usize,
    pub glyph_banks: usize,
    pub glyph_banks_loaded: usize,
    pub counts_fonts: usize,
    pub strip_bank: usize,
}

impl MemoryStats {
    /// Total tracked CPU heap bytes across major `Recognizer` components.
    pub fn total_bytes(&self) -> usize {
        self.items_matcher
            + self.goods_matcher
            + self.equipment_matcher
            + self.shared_templates
            + self.catalog_caches
            + self.glyph_banks
            + self.counts_fonts
            + self.strip_bank
    }
}

impl Recognizer {
    /// Reports approximate CPU heap occupancy across major `Recognizer` components.
    pub fn memory_stats(&self) -> MemoryStats {
        let mut glyph_banks = 0usize;
        let mut glyph_banks_loaded = 0usize;
        for slot in &self.texts {
            if let Some(t) = slot.get() {
                glyph_banks_loaded += 1;
                glyph_banks +=
                    t.glyphs.heap_bytes() + t.fonts.get().map_or(0, glyph::Fonts::heap_bytes);
            }
        }
        let items_bank = self.items.matcher().bank();
        let goods_bank = self.goods.matcher().bank();
        let equip_bank = self.equipment.matcher().bank();
        let (shared_templates, items_extra, goods_extra) = if Arc::ptr_eq(items_bank, goods_bank) {
            (items_bank.heap_bytes(), 0, 0)
        } else {
            (0, items_bank.heap_bytes(), goods_bank.heap_bytes())
        };
        MemoryStats {
            items_matcher: self.items.matcher().own_heap_bytes() + items_extra,
            goods_matcher: self.goods.matcher().own_heap_bytes() + goods_extra,
            equipment_matcher: self.equipment.matcher().own_heap_bytes() + equip_bank.heap_bytes(),
            shared_templates,
            catalog_caches: self.items.cache_heap_bytes() + self.equipment.cache_heap_bytes(),
            glyph_banks,
            glyph_banks_loaded,
            counts_fonts: self.counts.get().map_or(0, glyph::Fonts::heap_bytes),
            strip_bank: self.strips.get().map_or(0, strip::StripBank::heap_bytes),
        }
    }

    /// Pre-uploads icon templates for items, equipment, and shops to the GPU backend.
    pub fn warm_gpu(&self) -> bool {
        let a = self.items.matcher().warm_gpu();
        let b = self.equipment.matcher().warm_gpu();
        let c = self.goods.warm_gpu();
        a && b && c
    }

    /// The work tab against the items and equipment held and the credits.
    pub fn work_rows(
        &self,
        items: &[Row],
        equipment: &[Row],
        credits: Option<u64>,
    ) -> work::WorkRows {
        let counts = |rows: &[Row]| -> HashMap<i64, Count> {
            rows.iter().map(|r| (r.id, r.count)).collect()
        };
        let (items_held, equipment_held) = (counts(items), counts(equipment));
        let (goods, pieces) = (self.items.entries(), self.equipment.entries());
        let stages = &self.stages;
        let golden = work::golden(&self.planner.growers);
        work::WorkRows {
            slots: work::slots(&self.planner.pieces, pieces, &golden, &equipment_held),
            // The missions are played in a campaign, which doubles the drops.
            farm: work::farm(
                &self.planner.pieces,
                pieces,
                &golden,
                &stages.missions,
                &equipment_held,
                2,
            ),
            bounties: kinds::bounties(
                &stages.bounties,
                goods,
                |e| self.kind(e),
                &items_held,
                &self.person_needs,
            ),
            scrimmages: work::places(
                &stages.scrimmages,
                pieces,
                |e| Some(e.category.clone()),
                &equipment_held,
                &HashMap::<i64, u64>::new(),
            ),
            commissions: work::commissions(
                &stages.commissions,
                credits,
                self.raise_cost(),
                &self.planner.growth.reports,
                goods,
                &items_held,
            ),
            schools: work::school_rows(
                &self.schools(),
                &self.planner.growth.weapon_parts,
                self.planner
                    .growth
                    .weapon_exp
                    .get(WEAPON_TOP - 1)
                    .copied()
                    .unwrap_or(0),
                &equipment_held,
            ),
        }
    }

    /// The students' elephs the hard missions drop (see `work::hard`), counted
    /// against the `items` held and the `students` read, those `reserved` marked.
    pub fn hard(
        &self,
        items: &[Row],
        students: &[watch::StudentRow],
        reserved: &std::collections::BTreeSet<strategy::Reserve>,
    ) -> Vec<work::HardCard> {
        let held: HashMap<i64, Count> = items.iter().map(|r| (r.id, r.count)).collect();
        let elephs: HashMap<i64, &Item> = self
            .items
            .entries()
            .iter()
            .filter(|e| e.category == "SecretStone")
            .map(|e| (e.id, e))
            .collect();
        let student = |id: i64| {
            let now = students
                .iter()
                .find(|s| s.id == id)
                .and_then(|s| plan::star_of(&s.training));
            work::HardStudent {
                name: self
                    .students
                    .iter()
                    .find(|(i, _)| *i == id)
                    .map_or_default(|(_, name)| name.clone()),
                first: self
                    .planner
                    .growers
                    .iter()
                    .find(|g| g.id == id)
                    .map_or(0, |g| g.star),
                now,
            }
        };
        let reserved = |id| {
            reserved.contains(&strategy::Reserve {
                shop: work::HARD.to_owned(),
                id,
                coin: work::AP.to_owned(),
            })
        };
        work::hard(
            &self.stages.hard,
            |id| elephs.get(&id).copied(),
            student,
            &held,
            reserved,
        )
    }

    /// The item and equipment tabs' tables by kind (see `kinds::Kinds`), with
    /// how many `items` and `equipment` are held and, for the skill materials
    /// and the ooparts, what one student takes.
    pub fn kinds(&self, items: &[Row], equipment: &[Row]) -> kinds::Kinds {
        let counts = |rows: &[Row]| -> HashMap<i64, Count> {
            rows.iter().map(|r| (r.id, r.count)).collect()
        };
        let (items_held, equipment_held) = (counts(items), counts(equipment));
        let goods = self.items.entries();
        let kind = |e: &Item| self.kind(e);
        let needs = &self.person_needs;
        kinds::Kinds {
            secret: kinds::secret(goods, &items_held, needs),
            skill_boxes: kinds::skill_boxes(&self.boxes, goods, kind, &items_held),
            schools: kinds::schools(goods, kind, &items_held, needs),
            oopart_boxes: kinds::oopart_boxes(&self.boxes, goods, kind, &items_held),
            ooparts: kinds::ooparts(goods, kind, &items_held, needs),
            blueprints: kinds::blueprints(
                &self.planner.pieces,
                self.equipment.entries(),
                &equipment_held,
            ),
            print_boxes: kinds::print_boxes(
                &self.boxes,
                goods,
                self.equipment.entries(),
                &items_held,
            ),
            enhancements: kinds::enhancements(
                self.equipment.entries(),
                &equipment_held,
                |category| self.feed(category),
            ),
            coins: kinds::coins(goods, &items_held),
        }
    }

    /// What an enhancement material of `category` feeds, as the work tab counts
    /// it: the orbs a student's equipment from T1 to T10, the parts a unique
    /// weapon from Lv1 to its cap at the rate its weapon type takes them.
    fn feed(&self, category: &str) -> kinds::Feed {
        let growth = &self.planner.growth;
        if category == "Exp" {
            return kinds::Feed {
                exp: growth.orbs.clone(),
                rate: 1.0,
                each: self.orbs_each(),
            };
        }
        let of_kind = |id: &i64| {
            self.equipment
                .entries()
                .iter()
                .any(|e| e.id == *id && e.category == category)
        };
        kinds::Feed {
            exp: growth
                .weapon_parts
                .iter()
                .copied()
                .filter(|(id, _)| of_kind(id))
                .collect(),
            rate: self.part_rate(Some(category)),
            each: growth.weapon_exp.get(WEAPON_TOP - 1).copied().unwrap_or(0),
        }
    }

    /// The rate the weapon types a kind of parts suits take them at (the game's
    /// `CharacterWeaponExpBonus`); 1 for a kind no type takes more of.
    fn part_rate(&self, kind: Option<&str>) -> f64 {
        self.planner
            .growth
            .weapon_bonus
            .iter()
            .find(|(_, k, _)| Some(k.as_str()) == kind)
            .map_or(1.0, |(_, _, rate)| f64::from(*rate) / 10_000.0)
    }

    /// The scrimmages' schools (see `work::School`): the parts each drops, of
    /// the kind its first drop is, and the rate and share of students of the
    /// weapon types that kind suits (the game's `CharacterWeaponExpBonus`).
    fn schools(&self) -> Vec<work::School> {
        let growth = &self.planner.growth;
        let kind_of = |id: i64| {
            self.equipment
                .entries()
                .iter()
                .find(|e| e.id == id)
                .map(|e| e.category.clone())
        };

        let typed: Vec<&str> = self
            .planner
            .growers
            .iter()
            .filter_map(|g| g.weapon.as_deref())
            .collect();
        self.stages
            .scrimmages
            .iter()
            .map(|place| {
                let kind = place.drops.first().copied().and_then(kind_of);
                // The school's kind among those the weapon takes more of (the pins suit all).
                let suited = |weapon: &str| {
                    growth
                        .weapon_bonus
                        .iter()
                        .any(|(w, k, _)| w == weapon && Some(k.as_str()) == kind.as_deref())
                };
                let rate = self.part_rate(kind.as_deref());
                let share = if typed.is_empty() {
                    0.0
                } else {
                    typed.iter().filter(|w| suited(w)).count() as f64 / typed.len() as f64
                };
                work::School {
                    drops: place.drops.clone(),
                    rate,
                    share,
                }
            })
            .collect()
    }

    /// The month-end shops' purchase plan (see `strategy::shops`) of the
    /// `shops` read, each good `held` so many: the goods the plan lists (see
    /// `Prices::planned`) by worth, an eleph barred once its student's unique
    /// weapon has its 4th star (the user's of 2026-10-16: 「固有4に達した後は
    /// 購入できなくなる」).
    pub fn month_end(
        &self,
        shops: &[shop::ShopRow],
        students: &[watch::StudentRow],
        held: impl Fn(i64) -> Option<Count>,
        reserved: &std::collections::BTreeSet<strategy::Reserve>,
    ) -> Vec<strategy::PlanShop> {
        let done = |id: i64| {
            students
                .iter()
                .any(|s| s.id == id && matches!(s.training.weapon, Some(Some(w)) if w.stars >= 4))
        };
        strategy::shops(
            shops,
            |shop, id| {
                Some(strategy::Listing {
                    group: self.prices.planned(shop, id)?,
                    worth: (self.prices.rank(id), id),
                    barred: self.prices.is_kind(id, "神名文字") && done(id),
                    held: held(id),
                })
            },
            reserved,
        )
    }

    /// The orb exp a student's equipment takes from T1 to T10 (see
    /// `work::orbs_each`), each tier's top as its pieces have it.
    fn orbs_each(&self) -> u64 {
        let growth = &self.planner.growth;
        let tops: Vec<u8> = (1..=growth.equipment_exp.len())
            .map(|tier| {
                self.planner
                    .pieces
                    .iter()
                    .filter(|p| usize::from(p.tier) == tier)
                    .map(|p| p.max_level)
                    .max()
                    .unwrap_or(1)
            })
            .collect();
        work::orbs_each(&growth.equipment_exp, &tops, &growth.orbs)
    }

    /// The credits and the report exp a student takes from Lv1, untrained, to
    /// the default target with the unique weapon's 4th star and its level cap
    /// (the user's measure, 2026-10-13: level, skills, equipment, stars and the
    /// weapon, their credits); the first student SchaleDB lists stands for all.
    fn raise_cost(&self) -> (u64, u64) {
        let Some(grower) = self.planner.growers.first() else {
            return (0, 0);
        };
        let fresh = student::Training {
            level: Some(1),
            rarity: Some(1),
            bond: Some(1),
            skills: [Some(1); 4],
            weapon: Some(None),
            equipment: [Some(student::Gear { tier: 1 }); 3],
            gear: Some(0),
            ability: [Some(0); 3],
        };
        let target = plan::Target {
            star: Some(8),
            ..plan::Target::default()
        };
        let needs = self.planner.needs(
            &BTreeMap::from([(grower.id, target)]),
            &BTreeMap::from([(grower.id, fresh)]),
        );
        let growth = &self.planner.growth;
        let weapon =
            growth.weapon_exp.get(WEAPON_TOP - 1).copied().unwrap_or(0) * growth.weapon_credits;
        (needs.credits + weapon, needs.report_exp)
    }

    /// What the `targets` take against what is held, line by line (credits,
    /// report exp, orb exp, then items in id order); the blueprints slot by
    /// slot; and the parts that could not be counted, their students named.
    pub fn plan_rows(
        &self,
        targets: &BTreeMap<i64, plan::Target>,
        students: &[watch::StudentRow],
        items: &[Row],
        equipment: &[Row],
        credits: Option<u64>,
    ) -> (
        Vec<plan::NeedRow>,
        Vec<plan::BlueprintRow>,
        Vec<plan::UnknownRow>,
    ) {
        use plan::{Held, Kind, NeedRow, held};
        let trained = students.iter().map(|s| (s.id, s.training)).collect();
        let needs = self.planner.needs(targets, &trained);
        let counts = |rows: &[Row]| -> HashMap<i64, Count> {
            rows.iter().map(|r| (r.id, r.count)).collect()
        };
        let (items_held, equipment_held) = (counts(items), counts(equipment));
        let growth = &self.planner.growth;
        let line = |kind, id, entry: Option<&Item>, need, have| NeedRow {
            kind,
            id,
            name: entry.map_or_default(|e| e.name.clone()),
            icon: entry.map_or_default(|e| e.icon.clone()),
            family: (kind == Kind::Item)
                .then(|| self.prices.family(id))
                .flatten(),
            need,
            have,
        };
        let entry = |list: List, id: i64| self.catalog(list).entries().iter().find(|e| e.id == id);
        let mut rows = vec![
            line(
                Kind::Credits,
                0,
                None,
                needs.credits,
                credits.map(Held::Exact),
            ),
            line(
                Kind::ReportExp,
                0,
                None,
                needs.report_exp,
                Some(held(&items_held, &growth.reports)),
            ),
            line(
                Kind::OrbExp,
                0,
                None,
                needs.orb_exp,
                Some(held(&equipment_held, &growth.orbs)),
            ),
        ];
        rows.retain(|r| r.need > 0);
        rows.extend(needs.items.iter().map(|(&id, &need)| {
            line(
                Kind::Item,
                id,
                entry(List::Items, id),
                need,
                Some(held(&items_held, &[(id, 1)])),
            )
        }));
        let blueprints = plan::blueprints(
            &needs.equipment,
            &self.planner.pieces,
            self.equipment.entries(),
            &equipment_held,
        );
        let unknown = needs
            .unknown
            .into_iter()
            .map(|(id, part)| plan::UnknownRow {
                id,
                name: students
                    .iter()
                    .find(|s| s.id == id)
                    .map_or_default(|s| s.name.clone()),
                part,
            })
            .collect();
        (rows, blueprints, unknown)
    }

    /// The lines of the `plan` that fall short, each with what could make it
    /// up (see `supply::Source`): the choice boxes (fewest choices first, the
    /// `items` counting those held), for elephs the fragments at the rate the
    /// カケラ(文字) shop showed, and the goods the `shops` read this month
    /// (`now` local time) sell, shop by shop in the menu's order, each coin from
    /// the plain one; then the `blueprints` short (see `supply::blueprint_lines`).
    pub fn procure_rows(
        &self,
        plan: &[plan::NeedRow],
        blueprints: &[plan::BlueprintRow],
        items: &[Row],
        shops: &[shop::ShopRow],
        now: &str,
    ) -> Vec<supply::ProcureLine> {
        let held = |id: i64| amount(items.iter().find(|r| r.id == id).map(|r| r.count));
        let read: Vec<&shop::ShopRow> = shops
            .iter()
            .filter(|s| s.name != shop::LASTING)
            .filter(|s| !(s.resets && shop::period(&s.read_at) < shop::period(now)))
            .collect();
        let for_sale = self.for_sale(&read);
        let entries = self.items.entries();
        let named = |id: i64| entries.iter().find(|e| e.id == id);
        let fragments = self.coin_item(shop::LASTING, 0);
        let source = |b: &supply::ChoiceBox| supply::Source::Box {
            id: b.id,
            name: named(b.id).map_or_default(|e| e.name.clone()),
            icon: named(b.id).map_or_default(|e| e.icon.clone()),
            held: held(b.id),
            choices: b.choices.len(),
        };
        let mut lines: Vec<supply::ProcureLine> = supply::shorts(plan)
            .into_iter()
            .map(|(kind, id, short)| {
                let line = plan.iter().find(|r| r.kind == kind && r.id == id);
                let boxes = supply::boxes_for(kind, id, &self.boxes).into_iter();
                let mut sources: Vec<supply::Source> = boxes.map(source).collect();
                let eleph = kind == plan::Kind::Item && self.prices.is_kind(id, "神名文字");
                if let (true, Some(coin), Some(offer)) = (eleph, fragments, kakera_offer(shops, id))
                    && let (Some(rate), true) = (offer.shown, offer.left > 0)
                {
                    sources.push(supply::Source::Fragments {
                        name: named(coin).map_or_default(|e| e.name.clone()),
                        icon: named(coin).map_or_default(|e| e.icon.clone()),
                        held: held(coin),
                        rate,
                        left: offer.left,
                    });
                }
                sources.extend(for_sale.iter().filter(|f| f.line == (kind, id)).map(|f| {
                    let coin = &read[f.shop].coins[f.coin];
                    supply::Source::Shop {
                        shop: read[f.shop].name.clone(),
                        coin: coin.name.clone(),
                        icon: coin.icon.clone(),
                        held: coin.held.map(|c| amount(Some(c))),
                        price: f.price,
                        gives: f.gives,
                        left: f.left,
                    }
                }));
                supply::ProcureLine {
                    kind,
                    id,
                    name: line.map_or_default(|r| r.name.clone()),
                    icon: line.map_or_default(|r| r.icon.clone()),
                    short,
                    sources,
                }
            })
            .collect();
        lines.extend(supply::blueprint_lines(blueprints, &self.boxes, source));
        lines
    }

    /// The goods the `shops` sell, each coin from the plain one and the goods
    /// in the shop's order, and what each makes up: an item, the credits
    /// (クレジットポイント), or the exp of a report.
    fn for_sale(&self, shops: &[&shop::ShopRow]) -> Vec<supply::ForSale> {
        let credits = shop::CURRENCY_GOODS + 1;
        let mut for_sale = Vec::new();
        for (at, row) in shops.iter().enumerate() {
            for coin in 0..row.coins.len() {
                for good in &row.goods {
                    let Some(Some(offer)) = good.offers.get(coin) else {
                        continue;
                    };
                    let Some(price) = offer.price.filter(|_| offer.left > 0) else {
                        continue;
                    };
                    let gives = u64::from(price.amount);
                    let report = self.planner.growth.reports.iter().find(|r| r.0 == good.id);
                    let (line, gives) = if good.id == credits {
                        ((plan::Kind::Credits, 0), gives)
                    } else if let Some(&(_, exp)) = report {
                        ((plan::Kind::ReportExp, 0), gives * exp)
                    } else {
                        ((plan::Kind::Item, good.id), gives)
                    };
                    for_sale.push(supply::ForSale {
                        shop: at,
                        coin,
                        good: good.id,
                        left: offer.left,
                        price: price.price,
                        line,
                        gives,
                    });
                }
            }
        }
        for_sale
    }

    /// Takes from the lists what the `parts` of student `id` took from one training to
    /// the other (see `ledger::charge`).
    pub fn charge(
        &self,
        id: i64,
        training: (&student::Training, &student::Training),
        parts: &[plan::Part],
        items: &mut tally::Tally,
        equipment: &mut tally::Tally,
    ) {
        ledger::charge(
            &self.planner,
            &self.boxes,
            id,
            training,
            parts,
            items,
            equipment,
        );
    }

    /// What a purchase of `offer` in `shop` gives: the list that counts it, its id there
    /// and how many; none for the credits, read off the screen, and for a good whose
    /// terms the shop's rules lack.
    pub fn purchase(&self, shop: &str, offer: &shop::Offer) -> Option<(List, i64, u32)> {
        let (list, id) = ledger::counted(offer.id)?;
        let terms = self.prices.find(shop, offer.id, offer.coin, offer.price)?;
        Some((list, id, terms.amount))
    }

    /// The item a shop's coin is (as `shop::Seen::held` tells it), where it is one.
    pub fn coin_item(&self, shop: &str, coin: usize) -> Option<i64> {
        let name = self.prices.coins(shop).get(coin)?;
        let items = self.items.entries();
        items.iter().find(|i| &i.name == name).map(|i| i.id)
    }

    /// The shops' goods: the items and the few the item list lacks.
    pub fn shop_goods(&self) -> &[Item] {
        &self.shop_goods
    }

    /// The shelves in the menu's order, their offers' items named; a coin that
    /// is an item held as `items` count it.
    pub fn shop_rows(
        &self,
        shelves: &BTreeMap<String, shop::Shelf>,
        items_held: &HashMap<i64, Count>,
    ) -> Vec<shop::ShopRow> {
        let items = self.items.entries();
        let good = |id: i64| self.shop_goods.iter().find(|g| g.id == id);
        let named = |id: i64| good(id).map_or_default(|g| g.name.clone());
        let item = |name: &str| items.iter().find(|i| i.name == name);
        let icon = |id: i64| good(id).map(|g| g.icon.clone());
        shop::SHOPS
            .iter()
            .filter_map(|&name| {
                let kept = shelves.get(name)?;
                let coins = self.prices.coins(name);
                // The coins in id order: the plain coin before the rare.
                let mut order: Vec<usize> = (0..coins.len()).collect();
                order.sort_by_key(|&i| item(&coins[i]).map_or(i64::MAX, |e| e.id));
                let coin_rows = order
                    .iter()
                    .map(|&i| shop::CoinRow {
                        held: match item(&coins[i]) {
                            Some(e) => items_held.get(&e.id).copied(),
                            None => kept
                                .held
                                .get(i)
                                .copied()
                                .flatten()
                                .and_then(|n| u32::try_from(n).ok())
                                .map(Count::Exact),
                        },
                        at: u8::try_from(i).unwrap_or_default(),
                        name: coins[i].clone(),
                        icon: item(&coins[i])
                            .map(|e| e.icon.clone())
                            .or_else(|| {
                                let c = self.currency.iter().find(|c| c.name == coins[i]);
                                c.map(|c| c.icon.clone())
                            })
                            .unwrap_or_default(),
                    })
                    .collect();
                let mut goods: Vec<_> = shop::goods(&kept.offers, coins.len())
                    .into_iter()
                    .map(|(id, offers)| shop::GoodRow {
                        id,
                        name: named(id),
                        icon: icon(id).unwrap_or_default(),
                        sold: offers.iter().flatten().all(|o| o.left == 0),
                        rarity: good(id).and_then(|g| g.rarity),
                        eleph: self.prices.is_kind(id, "神名文字"),
                        offers: order
                            .iter()
                            .map(|&i| {
                                offers[i].map(|o| shop::OfferRow {
                                    left: o.left,
                                    price: self.prices.find(name, id, o.coin, o.price),
                                    shown: o.price,
                                    coin: o.coin,
                                })
                            })
                            .collect(),
                    })
                    .collect();
                // What is worth buying first, those the plain coin buys before
                // the rare's; the goods bought up last.
                goods.sort_by_key(|g| {
                    let (kind, had, came) = self.prices.rank(g.id);
                    let coin = g.offers.iter().position(Option::is_some);
                    (g.sold, kind, coin, had, came, g.id)
                });
                Some(shop::ShopRow {
                    name: name.to_owned(),
                    read_at: kept.read_at.clone(),
                    resets: name != shop::LASTING,
                    coins: coin_rows,
                    goods,
                })
            })
            .collect()
    }

    /// Whether some good of `shop` costs what its card shows (read with it).
    pub fn reads_price(&self, shop: &str) -> bool {
        self.prices.reads_price(shop)
    }

    /// The shop screen (see `shop::Goods::read`); `None` on any other screen.
    pub fn read_shop(&self, image: &RgbImage) -> Option<shop::Seen> {
        self.goods.read_with(
            image,
            || (&self.texts(image).glyphs, self.strips()),
            &self.prices,
        )
    }

    /// Reads visible cards on the overlay-only Tactical Challenge (`戦術対抗戦`) shop screen
    /// when the top-left title and chosen menu entry have already confirmed `shop::ARENA_SCREEN`.
    pub fn read_arena_shop_cards(&self, image: &RgbImage) -> Vec<shop::VisibleCard> {
        self.goods.read_arena_cards(image, &self.prices)
    }

    /// Reads the overlay-only Tactical Challenge (`戦術対抗戦`) shop screen: confirms the menu
    /// entry via `shop::told` and returns its visible cards, or `None` on any other screen.
    pub fn read_arena_shop(&self, image: &RgbImage) -> Option<Vec<shop::VisibleCard>> {
        if shop::told(image, &self.texts(image).glyphs) != Some(shop::ARENA_SCREEN) {
            return None;
        }
        Some(self.read_arena_shop_cards(image))
    }

    /// The screen whose title the top left writes (see `title`).
    pub fn read_title(&self, image: &RgbImage) -> Option<&'static str> {
        title::read(image, &self.texts(image).glyphs)
    }

    /// Reads the 学園交流会 (Scrimmage) sub-screen and remaining ticket count from a
    /// normalized frame; returns `None` on any non-scrimmage screen.
    pub fn read_scrimmage(&self, image: &RgbImage) -> Option<scrimmage::ScrimmageSeen> {
        let texts = self.texts(image);
        scrimmage::read(image, &texts.glyphs, texts.fonts())
    }

    /// Reads the 学園交流会 (Scrimmage) sub-screen and ticket count when the top-left title
    /// has already been matched as `"学園交流会"`.
    pub(crate) fn read_scrimmage_after_title(
        &self,
        image: &RgbImage,
    ) -> Option<scrimmage::ScrimmageSeen> {
        let texts = self.texts(image);
        scrimmage::read_after_title(image, texts.fonts())
    }

    /// Reads the 特別依頼 (Special Commission) sub-screen from a normalized frame; returns
    /// `None` on any non-commission screen.
    pub fn read_commission(&self, image: &RgbImage) -> Option<commission::CommissionSeen> {
        let texts = self.texts(image);
        commission::read(image, &texts.glyphs, texts.fonts())
    }

    /// Reads the 特別依頼 (Special Commission) sub-screen when the top-left title has already
    /// been matched as `"特別依頼"`.
    pub(crate) fn read_commission_after_title(
        &self,
        image: &RgbImage,
    ) -> Option<commission::CommissionSeen> {
        let texts = self.texts(image);
        commission::read_after_title(image, texts.fonts())
    }

    /// Reads the 任務 (Mission) screen state (Area number, Normal/Hard tab, and visible
    /// stage rows with their `入場` button rectangles), regardless of whether a campaign is
    /// active.
    pub fn read_mission(&self, image: &RgbImage) -> Option<mission::MissionSeen> {
        let texts = self.texts(image);
        mission::read(image, &texts.glyphs, texts.fonts())
    }

    /// Reads the 任務 (Mission) screen state when the top-left title has already been
    /// matched as `"任務"`.
    pub(crate) fn read_mission_after_title(
        &self,
        image: &RgbImage,
    ) -> Option<mission::MissionSeen> {
        let texts = self.texts(image);
        mission::read_after_title(image, texts.fonts())
    }

    /// Reads the 指名手配 (Bounty) Location Select screen from a normalized frame; returns
    /// `None` on Stage Select or any non-bounty screen.
    pub fn read_bounty(&self, image: &RgbImage) -> Option<bounty::BountySeen> {
        let texts = self.texts(image);
        bounty::read(image, &texts.glyphs)
    }

    /// Reads the 指名手配 (Bounty) Location Select screen when the top-left title has already
    /// been matched as `"指名手配"`.
    pub(crate) fn read_bounty_after_title(&self, image: &RgbImage) -> Option<bounty::BountySeen> {
        let texts = self.texts(image);
        bounty::read_after_title(image, &texts.glyphs)
    }

    /// Reads the スケジュール (Schedule) Location Select screen from a normalized frame; returns
    /// `None` on chosen-location screens, dialogs, or non-schedule screens.
    pub fn read_schedule_list(&self, image: &RgbImage) -> Option<schedule::ScheduleSeen> {
        let texts = self.texts(image);
        schedule::read_list(image, &texts.glyphs)
    }

    /// Reads the スケジュール (Schedule) Location Select screen when the top-left title has
    /// already been matched as `"スケジュール"`.
    pub(crate) fn read_schedule_list_after_title(
        &self,
        image: &RgbImage,
    ) -> Option<schedule::ScheduleSeen> {
        let texts = self.texts(image);
        schedule::read_list_after_title(image, &texts.glyphs)
    }

    /// The schedule's location the chosen screen names (see `schedule::named`).
    pub fn read_location(&self, image: &RgbImage) -> Option<&'static schedule::Location> {
        schedule::named(image, &self.texts(image).glyphs)
    }

    /// Reads the スケジュールを選択 chosen-location overlay state from a normalized frame;
    /// returns `None` when the title, location name, or un-dimmed 「すべてのスケジュール」 button
    /// is missing.
    pub fn read_schedule_chosen(&self, image: &RgbImage) -> Option<schedule::ScheduleChosenSeen> {
        schedule::read_chosen(image, &self.texts(image).glyphs)
    }

    /// Reads the スケジュールを選択 chosen-location overlay state when `location` has already
    /// been identified from `read_location`.
    pub fn read_schedule_chosen_for_location(
        &self,
        image: &RgbImage,
        location: &'static schedule::Location,
    ) -> Option<schedule::ScheduleChosenSeen> {
        schedule::read_chosen_for_location(image, location)
    }

    /// The schedule's location whose first room the dialog's top left card
    /// names (see `schedule::first_room`).
    pub fn read_first_room(&self, image: &RgbImage) -> Option<&'static schedule::Location> {
        schedule::first_room(image, &self.texts(image).glyphs)
    }

    /// Reads the 「すべてのスケジュール」 (All Schedules) room selection dialog from a normalized
    /// frame; returns `None` on non-dialog screens or when dimmed by a sub-dialog.
    pub fn read_schedule_rooms(&self, image: &RgbImage) -> Option<schedule::ScheduleRoomsSeen> {
        schedule::read_rooms_dialog(image, &self.texts(image).glyphs)
    }

    /// Reads the 「すべてのスケジュール」 room selection dialog when `location` has already been
    /// identified from `read_first_room_in_crop`.
    pub fn read_schedule_rooms_for_location(
        &self,
        image: &RgbImage,
        location: &'static schedule::Location,
    ) -> Option<schedule::ScheduleRoomsSeen> {
        schedule::read_rooms_dialog_for_location(image, location)
    }

    pub fn students(&self) -> &[(i64, String)] {
        &self.students
    }

    /// The ids of Aoi's own whose students SchaleDB now lists, each with
    /// SchaleDB's id (see `Kept::renumber`).
    pub fn renamed(&self) -> &[(i64, i64)] {
        &self.renamed
    }

    /// The references of the texts read in a window (see `glyph::bank`).
    pub fn glyphs(&self) -> &glyph::bank::Bank {
        &self.texts_for_width(screen::WIDTHS[0]).glyphs
    }

    /// The references `image` is read with (see `texts`): the bank, and the
    /// text styles among it.
    pub fn references(&self, image: &RgbImage) -> (&glyph::bank::Bank, &glyph::Fonts) {
        let texts = self.texts(image);
        (&texts.glyphs, texts.fonts())
    }

    /// Checks only a top-bar strip ROI (`norm_w` wide) to tell whether the frame may be a list
    /// or student screen before reading back the full frame from GPU.
    #[cfg(windows)]
    pub(crate) fn top_strip_is_target(&self, top_strip: &RgbImage) -> bool {
        let approx_unit = (screen::unit(top_strip.width(), top_strip.height())
            * screen::STUDENT_UNIT)
            .round() as u32;
        let scores = screen::match_titles(top_strip, approx_unit, &self.all_titles);
        scores[0].max(scores[1]) >= LIST_TITLE_GATE || scores[2] >= screen::TITLE_MATCH
    }

    /// Reads only the raw top-left title word without inspecting lower screen regions
    /// (works on both full frames and top-bar strip ROIs).
    pub fn read_title_raw(&self, image: &RgbImage) -> Option<&'static str> {
        title::read_raw(image, &self.texts(image).glyphs)
    }

    /// Resolves a previously matched `raw` title word into the full screen title without
    /// re-running `title::read_raw`.
    pub(crate) fn read_title_after_raw(
        &self,
        image: &RgbImage,
        raw: &'static str,
    ) -> Option<&'static str> {
        title::read_after_raw(image, raw, &self.texts(image).glyphs)
    }

    /// Reads the schedule dialog's first room from a cropped `ROOM_AREA` ROI drawn at width
    /// `norm_w` and height `norm_h`.
    #[cfg(windows)]
    pub(crate) fn read_first_room_in_crop(
        &self,
        crop: &RgbImage,
        (norm_w, norm_h): (u32, u32),
    ) -> Option<&'static schedule::Location> {
        let u = screen::unit(norm_w, norm_h);
        let width = screen::width_read_at(u * 16.0 / 9.0);
        let texts = self.texts_for_width(width);
        schedule::first_room_in_crop(crop, u, &texts.glyphs)
    }

    /// Reads whatever the frame shows that can be read: a list in its default
    /// order, the student screen's 基本情報 tab, or a shop.
    ///
    /// Checks the small top-left title ROI first so non-target screens reject
    /// without scanning the full frame for cards.
    pub fn read_frame(&self, image: &RgbImage) -> Option<Frame> {
        let approx_unit =
            (screen::unit(image.width(), image.height()) * screen::STUDENT_UNIT).round() as u32;
        let scores = screen::match_titles(image, approx_unit, &self.all_titles);
        if scores[0].max(scores[1]) >= LIST_TITLE_GATE
            && let Some((list, cells, start)) =
                self.read_list_after_title_gate(image, (approx_unit, [scores[0], scores[1]]))
        {
            return Some(Frame::List(list, cells, start));
        }
        if scores[2] >= screen::TITLE_MATCH
            && let Some((id, training)) = self.read_student_after_title(image)
        {
            return Some(Frame::Student(id, training));
        }
        self.read_shop(image).map(Frame::Shop)
    }

    /// The credits the top bar shows; `None` where there is no bar, or its
    /// number reads as no such number.
    pub fn read_credits(&self, image: &RgbImage) -> Option<u64> {
        credit::read_strip(image, self.strips())
    }

    /// Reads the student screen: all of its 基本情報 tab, and the name plate
    /// (level, rarity, bond) on its other tabs, where a student is levelled up;
    /// any other screen gives `None`.
    pub fn read_student(&self, image: &RgbImage) -> Option<(Option<i64>, student::Training)> {
        let unit =
            (screen::unit(image.width(), image.height()) * screen::STUDENT_UNIT).round() as u32;
        screen::title_prepared(image, unit, std::slice::from_ref(&self.all_titles[2]))?;
        self.read_student_after_title(image)
    }

    fn read_student_after_title(
        &self,
        image: &RgbImage,
    ) -> Option<(Option<i64>, student::Training)> {
        let (tab, other_tab) = &self.student_tabs;
        let basic = screen::student_tab_prepared(image, tab);
        if !basic && !screen::student_tab_prepared(image, other_tab) {
            return None;
        }
        let texts = self.texts(image);
        let fonts = texts.fonts();
        // Run name recognition and training field OCR concurrently across two cores.
        let (id, training) = std::thread::scope(|scope| {
            let name_task = scope
                .spawn(|| student::name::read(image, &texts.glyphs, &texts.glyphs.index.names));
            let training = if basic {
                student::read(image, fonts)
            } else {
                student::plate(image, fonts)
            };
            let id = name_task.join().expect("student name worker panicked");
            (id, training)
        });
        Some((id, training))
    }

    pub fn catalog(&self, list: List) -> &Catalog {
        match list {
            List::Items => &self.items,
            List::Equipment => &self.equipment,
        }
    }

    /// The tally's tracked counts of `list`, in the default list order.
    pub fn rows(&self, list: List, tally: &tally::Tally) -> Vec<Row> {
        self.catalog(list).rows(tally.counts())
    }

    /// Reads the fully visible cells in reading order as cells of `list`.
    pub fn read(&self, image: &RgbImage, list: List) -> Vec<Cell> {
        self.catalog(list)
            .read_cards(image, &grid::find_cards(image), self.counts(), None)
    }

    /// Reads the cells, and whether the list's start shows, when the frame
    /// shows a list sorted the default way, ascending; any other screen or
    /// order gives `None`. A card not cut leaves a cell told nothing where it
    /// stood (see `catalog::with_breaks`).
    pub fn read_list(&self, image: &RgbImage) -> Option<(List, Vec<Cell>, bool)> {
        let approx_unit =
            (screen::unit(image.width(), image.height()) * screen::STUDENT_UNIT).round() as u32;
        let scores = screen::match_titles(image, approx_unit, &self.all_titles[..2]);
        if scores[0].max(scores[1]) < LIST_TITLE_GATE {
            return None;
        }
        self.read_list_after_title_gate(image, (approx_unit, [scores[0], scores[1]]))
    }

    fn read_list_after_title_gate(
        &self,
        image: &RgbImage,
        (approx_unit, approx_scores): (u32, [f32; 2]),
    ) -> Option<(List, Vec<Cell>, bool)> {
        let (panel, cards) = grid::find(image)?;
        if !screen::sorted_by_default_prepared(image, panel.card_height, &self.sort_template) {
            return None;
        }
        let idx = if panel.card_height == approx_unit {
            screen::pick_title(&approx_scores)?
        } else {
            screen::title_prepared(image, panel.card_height, &self.all_titles[..2])?
        };
        let list = self.list_kinds[idx];
        let cells = self
            .catalog(list)
            .read_cards(image, &cards, self.counts(), None);
        let cells = catalog::with_breaks(cells, &grid::follows(&panel, &cards));
        Some((list, cells, panel.shows_start))
    }
}

/// Preliminary title NCC gate before running full card-grid detection.
const LIST_TITLE_GATE: f32 = 0.70;

/// The unique weapon's level cap at its 4th star.
const WEAPON_TOP: usize = 60;

/// How many of the shops' good `id` are held, as its list counts it: an item
/// in the item list, an equipment entry (`shop::EQUIPMENT_GOODS`) in the
/// equipment list, the credits (`shop::CURRENCY_GOODS`) as read; none held
/// where its list was read, `None` where it never was.
pub fn good_held(id: i64, items: &[Row], equipment: &[Row], credits: Option<u64>) -> Option<Count> {
    let counted = |rows: &[Row], id: i64| {
        (!rows.is_empty()).then(|| {
            rows.iter()
                .find(|r| r.id == id)
                .map_or(Count::Exact(0), |r| r.count)
        })
    };
    if id >= shop::CURRENCY_GOODS {
        credits
            .and_then(|c| u32::try_from(c).ok())
            .map(Count::Exact)
    } else if id >= shop::EQUIPMENT_GOODS {
        counted(equipment, id - shop::EQUIPMENT_GOODS)
    } else {
        counted(items, id)
    }
}

/// A count as a number, about as many where it is in thousands; none 0.
fn amount(count: Option<Count>) -> u64 {
    match count {
        Some(Count::Exact(n)) => u64::from(n),
        Some(Count::Thousands(k)) => u64::from(k) * 1000,
        None => 0,
    }
}

/// What the カケラ(文字) shop of `shops` sells of the eleph `id`.
fn kakera_offer(shops: &[shop::ShopRow], id: i64) -> Option<shop::OfferRow> {
    shops
        .iter()
        .find(|s| s.name == shop::LASTING)?
        .goods
        .iter()
        .find(|g| g.id == id)?
        .offers
        .first()
        .copied()
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// GitHub tells of a workflow it cannot read only after the push, by a run that fails at
    /// once (an expression with ": " in it, written without quotes, did so): each is read
    /// here as YAML before.
    #[test]
    fn the_workflows_are_yaml() {
        let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(".github/workflows");
        let mut read = Vec::new();
        for entry in std::fs::read_dir(&folder).expect("the workflows' folder") {
            let path = entry.expect("an entry of it").path();
            let text = std::fs::read_to_string(&path).expect("a workflow");
            let parsed: Result<serde_yaml::Value, _> = serde_yaml::from_str(&text);
            assert!(parsed.is_ok(), "{}: {:?}", path.display(), parsed.err());
            read.push(
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned()),
            );
        }
        read.sort();
        let (release, schaledb) = ("release.yml".to_owned(), "schaledb.yml".to_owned());
        assert_eq!(read, [Some(release), Some(schaledb)], "every workflow");
    }

    /// A student of the extra list SchaleDB now lists goes by SchaleDB's id, and
    /// the id of Aoi's own they had is told with it; the others keep theirs.
    #[test]
    fn a_student_schaledb_comes_to_list_goes_by_its_id() {
        let listed = vec![(10000, "アル".to_owned()), (10152, "ツムギ".to_owned())];
        let (names, renamed) = join_students(listed, ["ツムギ".to_owned(), "ミライ".to_owned()]);
        assert_eq!(
            names,
            [
                (10000, "アル".to_owned()),
                (10152, "ツムギ".to_owned()),
                (-2, "ミライ".to_owned()),
            ]
        );
        assert_eq!(renamed, [(-1, 10152)]);
    }

    /// A shop's good is held as its list counts it: an item in the item list,
    /// an equipment entry (チタン撃針) in the equipment list, the credits as
    /// read; none held where its list was read, unknown where it was not.
    #[test]
    fn a_good_is_held_as_its_list_counts_it() {
        let row = |id, n| Row {
            id,
            name: String::new(),
            icon: String::new(),
            tier: None,
            count: Count::Exact(n),
            rarity: None,
            eleph: false,
        };
        let (items, equipment) = ([row(9999, 3)], [row(43, 12)]);
        let held = |id| good_held(id, &items, &equipment, Some(132_577_090));
        assert_eq!(held(9999), Some(Count::Exact(3)));
        assert_eq!(held(10_019), Some(Count::Exact(0)));
        assert_eq!(held(shop::EQUIPMENT_GOODS + 43), Some(Count::Exact(12)));
        assert_eq!(
            held(shop::CURRENCY_GOODS + 1),
            Some(Count::Exact(132_577_090))
        );
        assert_eq!(good_held(9999, &[], &equipment, None), None);
        assert_eq!(
            good_held(shop::CURRENCY_GOODS + 1, &items, &equipment, None),
            None
        );
    }

    #[derive(Deserialize)]
    struct Fixture {
        image: String,
        list: List,
        cells: Vec<Label>,
    }

    #[derive(Deserialize)]
    struct Label {
        id: Option<i64>,
    }

    /// An entry missing from the snapshot (a new release) must never be read
    /// as a look-alike, nor make other cells wrong. Each labeled entry is
    /// removed in turn and the whole screenshot is read again.
    #[test]
    fn an_entry_missing_from_the_snapshot_is_never_misread() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let recognizer = Recognizer::load(&root.join("data")).unwrap();
        let fixtures: Vec<Fixture> = serde_json::from_str(
            &std::fs::read_to_string(root.join("tests/fixtures/labels.json")).unwrap(),
        )
        .unwrap();
        let mut wrong = Vec::new();
        for fixture in fixtures {
            let image = image::open(root.join("tests/fixtures").join(&fixture.image))
                .unwrap()
                .to_rgb8();
            let catalog = recognizer.catalog(fixture.list);
            let cards = grid::find_cards(&image);
            for id in fixture.cells.iter().filter_map(|l| l.id) {
                let missing = catalog.icon_of(id);
                let read = catalog.read_cards(&image, &cards, recognizer.counts(), missing);
                for (cell, label) in read.iter().zip(&fixture.cells) {
                    let expected = label.id.filter(|&l| l != id);
                    if cell.id.is_some() && cell.id != expected {
                        wrong.push(format!(
                            "{} without {id}: read {:?} where {:?} is",
                            fixture.image, cell.id, label.id
                        ));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    }

    #[test]
    fn lazy_glyph_banks_load_only_used_widths_and_share_item_templates() {
        let recognizer = Recognizer::embedded().expect("embedded data loads");
        let initial = recognizer.memory_stats();
        assert_eq!(
            initial.glyph_banks_loaded, 0,
            "no glyph bank should be decoded at startup"
        );
        assert_eq!(
            initial.counts_fonts, 0,
            "counts fonts should not be decoded at startup"
        );
        assert!(
            initial.items_matcher < 64 * 1024 && initial.goods_matcher < 64 * 1024,
            "items and goods matchers should share their IconBank instead of duplicating templates"
        );
        assert!(
            initial.shared_templates > 0,
            "shared template bank should be reported"
        );

        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let student_img = image::open(root.join("tests/fixtures/students/eimi.png"))
            .expect("student fixture opens")
            .to_rgb8();
        let norm = screen::normalize(&student_img).into_owned();
        assert!(
            recognizer.read_frame(&norm).is_some(),
            "student screen still reads with lazy glyph bank"
        );
        let after_student = recognizer.memory_stats();
        assert_eq!(
            after_student.glyph_banks_loaded, 1,
            "reading a single resolution must load only 1 of 4 glyph banks"
        );
    }

    #[test]
    fn continuous_frames_keep_caches_and_loaded_banks_bounded() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let fixtures = root.join("tests/fixtures");
        let recognizer = Recognizer::embedded().expect("embedded data loads");
        let samples: Vec<RgbImage> = [
            "items-16x9-list-top.png",
            "equipment-16x9-top.png",
            "shops/daikessen.png",
            "students/eimi.png",
            "other/home.png",
        ]
        .into_iter()
        .map(|rel| {
            let raw = image::open(fixtures.join(rel))
                .expect("fixture opens")
                .to_rgb8();
            screen::normalize(&raw).into_owned()
        })
        .collect();

        for img in &samples {
            let _ = recognizer.read_frame(img);
        }
        let after_first_pass = recognizer.memory_stats();
        for i in 0..1000usize {
            let _ = recognizer.read_frame(&samples[i % samples.len()]);
        }
        let after_1000 = recognizer.memory_stats();
        assert!(
            after_1000.catalog_caches < 128 * 1024,
            "catalog caches should remain tiny with 256-bit digest keys: {} bytes",
            after_1000.catalog_caches
        );
        assert_eq!(
            after_1000.catalog_caches, after_first_pass.catalog_caches,
            "repeated frames must not grow catalog caches"
        );
        assert_eq!(
            after_1000.glyph_banks_loaded, 1,
            "single-width steady-state loop must keep only 1 glyph bank loaded"
        );
    }
}
