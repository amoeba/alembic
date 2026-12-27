//! Wine prefixes that belong to games in Lutris, when it's installed with Flatpak.

use std::path::{Path, PathBuf};

use serde::Deserialize;

const GAMES: &str = ".var/app/net.lutris.Lutris/data/lutris/games";

#[derive(Debug, PartialEq)]
pub struct Game {
    pub name: String,
    pub prefix: PathBuf,
}

#[derive(Deserialize)]
struct GameFile {
    name: Option<String>,
    game: GameSection,
}

#[derive(Deserialize)]
struct GameSection {
    prefix: PathBuf,
}

pub fn games(home: &Path) -> Vec<Game> {
    super::wine::children(&home.join(GAMES))
        .into_iter()
        .filter(|path| path.extension().is_some_and(|extension| extension == "yml"))
        // Games that don't use Wine have no prefix.
        .filter_map(|path| parse(&std::fs::read_to_string(path).ok()?).ok())
        .collect()
}

fn parse(contents: &str) -> serde_yaml::Result<Game> {
    let file: GameFile = serde_yaml::from_str(contents)?;
    Ok(Game {
        name: file.name.unwrap_or_else(|| "Unknown Lutris Game".into()),
        prefix: file.game.prefix,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_games() {
        let game =
            parse("name: Test Game\ngame:\n  prefix: /tmp/prefix\nscript:\n  x: 1\n").unwrap();
        let expected = Game {
            name: "Test Game".into(),
            prefix: "/tmp/prefix".into(),
        };
        assert_eq!(game, expected);
        assert!(parse("name: Native Game\ngame:\n  exe: /bin/game\n").is_err());
    }
}
