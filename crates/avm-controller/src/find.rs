// SPDX-License-Identifier: Apache-2.0

//! Waits until the screen of a VM shows an excerpt (ADR-0044), for `shows`
//! and for a click on an excerpt.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use avm_picture::{Excerpt, Place, Shot};
use avm_storage::VmRecord;
use avm_test_spec::input::{ClickOn, Point, ScreenAction};

use crate::Controller;
use crate::excerpts::Excerpts;
use crate::screen::{GONE, InputClaim, LOOK_EVERY, pause};

/// The pointer may cover what is looked for, or change it: a button looks
/// different with the pointer on it. It moves away once this many pictures
/// had nothing, and not before this time: something that needs the pointer,
/// like a menu that is about to open, gets the chance to come.
const LOOKS_BEFORE_MOVING: u32 = 4;
const TIME_BEFORE_MOVING: Duration = Duration::from_secs(1);
/// How long the closest place is looked for, once it is too late.
const CLOSEST_TIME: Duration = Duration::from_secs(2);
/// An error names so many places.
const PLACES: usize = 5;

/// What a step or a call looks for, and what came of it.
pub(crate) struct Finder<'a> {
    excerpts: &'a Excerpts,
    /// Until when it looks: a moment, or a time for all excerpts together.
    until: Until,
    /// What it did, for the log of a step.
    pub(crate) notes: Vec<String>,
    /// The excerpt that it did not find, or not only once.
    pub(crate) missed: Option<Missed>,
    /// Whether it looks right now, for the `going` of its caller.
    pub(crate) looking: Rc<Cell<bool>>,
}

enum Until {
    Moment(Instant),
    Left(Duration),
}

/// An excerpt that was not where it should be.
pub(crate) struct Missed {
    /// The file with it.
    pub(crate) excerpt: Vec<u8>,
    /// The last picture of the screen, if there was one.
    pub(crate) screen: Option<Vec<u8>>,
}

/// Where the screen shows an excerpt.
struct Found {
    place: Place,
    /// The middle of it.
    middle: Point,
    /// The size of the screen.
    screen: (u32, u32),
}

/// What a wait has seen of the screen.
#[derive(Default)]
struct Seen {
    looks: u32,
    last: Option<(Vec<u8>, Shot)>,
    /// Why the last look had no picture.
    unseen: Option<String>,
}

impl<'a> Finder<'a> {
    pub(crate) fn until(excerpts: &'a Excerpts, moment: Instant) -> Self {
        Finder {
            excerpts,
            until: Until::Moment(moment),
            notes: Vec::new(),
            missed: None,
            looking: Rc::default(),
        }
    }

    pub(crate) fn within(excerpts: &'a Excerpts, time: Duration) -> Self {
        Finder {
            until: Until::Left(time),
            ..Finder::until(excerpts, Instant::now())
        }
    }
}

impl Controller {
    /// Waits until the screen of `vm` shows the excerpt `name` somewhere.
    pub(crate) fn wait_for_excerpt(
        &self,
        vm: &VmRecord,
        claim: &InputClaim,
        finder: &mut Finder<'_>,
        name: &str,
        going: &mut dyn FnMut() -> bool,
    ) -> Result<(), String> {
        let Place { x, y } = self.look_for(vm, claim, finder, name, false, going)?.place;
        finder.notes.push(format!("{name:?} is at ({x}, {y})"));
        Ok(())
    }

    /// Clicks in the middle of the excerpt `name`, once the screen shows it;
    /// refused if it shows it more than once.
    pub(crate) fn click_on_excerpt(
        &self,
        vm: &VmRecord,
        claim: &InputClaim,
        finder: &mut Finder<'_>,
        (name, click): (&str, &ScreenAction),
        going: &mut dyn FnMut() -> bool,
    ) -> Result<(), String> {
        let found = self.look_for(vm, claim, finder, name, true, going)?;
        let mut click = click.clone();
        if let ScreenAction::Click { on, .. } = &mut click {
            *on = ClickOn::At(found.middle);
        }
        self.carry_out(&vm.id, claim, &click, found.screen, going)?;
        let (at, middle) = (found.place, found.middle);
        finder.notes.push(format!(
            "{name:?} is at ({}, {}), clicked at ({}, {})",
            at.x, at.y, middle.x, middle.y
        ));
        Ok(())
    }

    fn look_for(
        &self,
        vm: &VmRecord,
        claim: &InputClaim,
        finder: &mut Finder<'_>,
        name: &str,
        once: bool,
        going: &mut dyn FnMut() -> bool,
    ) -> Result<Found, String> {
        finder.looking.set(true);
        let found = self.look_until_found(vm, claim, finder, name, once, going);
        finder.looking.set(false);
        found
    }

    fn look_until_found(
        &self,
        vm: &VmRecord,
        claim: &InputClaim,
        finder: &mut Finder<'_>,
        name: &str,
        once: bool,
        going: &mut dyn FnMut() -> bool,
    ) -> Result<Found, String> {
        let (file, excerpt) = finder.excerpts.open(name)?;
        let started = Instant::now();
        let until = match finder.until {
            Until::Moment(moment) => moment,
            Until::Left(time) => started + time,
        };
        let mut seen = Seen::default();
        let mut moved = false;
        let result = loop {
            // One more than an error names: then it says that there are more.
            let most = if once { PLACES + 1 } else { 1 };
            // From the first question on: a picture that comes late counts.
            let mut asked = None;
            let mut goes_on = || {
                let now = Instant::now();
                if now.duration_since(*asked.get_or_insert(now)) < LOOK_EVERY {
                    return true;
                }
                asked = Some(now);
                now < until && going()
            };
            let places = match self.look_once(vm, &excerpt, most, &mut seen, &mut goes_on)? {
                Some(places) => places,
                None if Instant::now() < until => return Err(GONE.to_owned()),
                None => {
                    break Err(format!(
                        "the screen could not be searched in time for {name:?}, because much of \
                         it looks nearly the same; cut a part that stands out more"
                    ));
                }
            };
            if once && places.len() > 1 {
                break Err(several(name, &places));
            }
            if let (Some(place), Some((_, shot))) = (places.first(), &seen.last) {
                let (width, height) = excerpt.size();
                break Ok(Found {
                    place: *place,
                    middle: Point {
                        x: place.x + width / 2,
                        y: place.y + height / 2,
                    },
                    screen: shot.size(),
                });
            }
            if !moved
                && seen.looks >= LOOKS_BEFORE_MOVING
                && started.elapsed() >= TIME_BEFORE_MOVING
            {
                moved = true;
                self.move_away(vm, claim, &seen, name, finder, going);
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break Err(never(name, &excerpt, &seen, until - started));
            }
            if let Err(gone) = pause(LOOK_EVERY.min(left), going)
                && Instant::now() < until
            {
                return Err(gone);
            }
        };
        if let Until::Left(time) = &mut finder.until {
            *time = time.saturating_sub(started.elapsed());
        }
        if result.is_err() {
            finder.missed = Some(Missed {
                excerpt: file.to_vec(),
                screen: seen.last.map(|(png, _)| png),
            });
        }
        result
    }

    /// Takes a picture and looks for the excerpt in it. Without a picture
    /// there is nothing on it; only a VM that is gone is an error. `None`
    /// when `going` ended the search.
    fn look_once(
        &self,
        vm: &VmRecord,
        excerpt: &Excerpt,
        most: usize,
        seen: &mut Seen,
        going: &mut dyn FnMut() -> bool,
    ) -> Result<Option<Vec<Place>>, String> {
        let shot = self.take_picture(&vm.id).and_then(|png| {
            // The same as before, where nothing was.
            if seen.last.as_ref().is_some_and(|(last, _)| *last == png) {
                return Ok(None);
            }
            let shot = Shot::read(&png).map_err(|why| format!("the picture {why}"))?;
            Ok(Some((png, shot)))
        });
        match shot {
            Ok(new) => {
                seen.looks += 1;
                seen.unseen = None;
                let Some((png, shot)) = new else {
                    return Ok(Some(Vec::new()));
                };
                let places = excerpt.find_in(&shot, most, going);
                seen.last = Some((png, shot));
                Ok(places)
            }
            // While a guest restarts there may be no screen for a moment.
            Err(why) if self.live.commands(&vm.id).is_some() => {
                seen.unseen = Some(why);
                Ok(Some(Vec::new()))
            }
            Err(why) => Err(self.no_picture(vm, &why).to_string()),
        }
    }

    /// Moves the pointer to where it covers the least.
    fn move_away(
        &self,
        vm: &VmRecord,
        claim: &InputClaim,
        seen: &Seen,
        name: &str,
        finder: &mut Finder<'_>,
        going: &mut dyn FnMut() -> bool,
    ) {
        let Some((_, shot)) = &seen.last else {
            return;
        };
        let (width, height) = shot.size();
        let corner = ScreenAction::Move(Point {
            x: width - 1,
            y: height - 1,
        });
        // The search goes on without it, too.
        if (self.carry_out(&vm.id, claim, &corner, (width, height), going)).is_ok() {
            finder.notes.push(format!(
                "moved the pointer to the lower right corner, because {name:?} did not show up"
            ));
        }
    }
}

fn several(name: &str, places: &[Place]) -> String {
    let named: Vec<String> = (places.iter().take(PLACES))
        .map(|p| format!("({}, {})", p.x, p.y))
        .collect();
    let many = match places.len() {
        n if n > PLACES => format!("more than {PLACES} places, such as {}", named.join(", ")),
        n => {
            let (last, first) = named.split_last().expect("there are several");
            format!("{n} places: {} and {last}", first.join(", "))
        }
    };
    format!(
        "{name:?} is in {many}. A click needs an excerpt that is there once, so cut a larger part"
    )
}

/// Why the excerpt was not found in `time`, and where the screen came
/// closest.
fn never(name: &str, excerpt: &Excerpt, seen: &Seen, time: Duration) -> String {
    let within = match time.as_secs_f64().round() {
        secs if secs >= 1.0 => format!(" within {secs} s"),
        _ => String::new(),
    };
    let missing = format!("{name:?} was not on the screen{within}.");
    let Some((_, shot)) = &seen.last else {
        let why = seen.unseen.as_deref().unwrap_or("nobody looked");
        return format!("{missing} The screen could not be seen: {why}");
    };
    let (width, height) = excerpt.size();
    let compared = excerpt.compared();
    match excerpt.closest_in(shot, CLOSEST_TIME) {
        None => format!(
            "{missing} It is larger than the screen: {width}x{height} pixels, and the screen is \
             {}x{}.",
            shot.size().0,
            shot.size().1
        ),
        Some(closest) if closest.differ * 2 > compared => {
            format!("{missing} Nothing similar was there.")
        }
        Some(closest) => format!(
            "{missing} The closest place is at ({}, {}): {} of {compared} pixels differ.",
            closest.place.x, closest.place.y, closest.differ
        ),
    }
}
