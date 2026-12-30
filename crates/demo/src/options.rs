//! The command line. Like the game's, options start with a single dash.

use anyhow::{Context, Result, ensure};

#[derive(Debug, PartialEq)]
pub struct Options {
    /// The game's `-a`: only shown, to tell clients apart.
    pub account: Option<String>,
    /// Size of the client area.
    pub size: (u32, u32),
    /// Frames a second while active, and while not.
    pub fps: u32,
    pub idle_fps: u32,
    /// Print the frame rate every second.
    pub log_fps: bool,
    /// Don't bring the window to the front when it opens.
    pub background: bool,
    /// Open without taking the keyboard; click to activate later.
    pub inactive: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            account: None,
            // The game's login screen.
            size: (800, 600),
            fps: 60,
            // About what the game limits itself to.
            idle_fps: 10,
            log_fps: false,
            background: false,
            inactive: false,
        }
    }
}

impl Options {
    /// Ignores what it doesn't know, so that it takes the game's own arguments.
    pub fn parse(mut args: impl Iterator<Item = String>) -> Result<Self> {
        let mut options = Self::default();
        while let Some(arg) = args.next() {
            let mut value = || args.next().with_context(|| format!("{arg} needs a value"));
            match arg.as_str() {
                "-a" => options.account = Some(value()?),
                "-size" => options.size = parse_size(&value()?)?,
                "-fps" => options.fps = parse_fps(&value()?)?,
                "-idle-fps" => options.idle_fps = parse_fps(&value()?)?,
                "-log-fps" => options.log_fps = true,
                "-background" => options.background = true,
                "-inactive" => options.inactive = true,
                // The game's others with a value, which could look like one of ours.
                "-h" | "-p" | "-v" => drop(value()?),
                _ => {}
            }
        }
        Ok(options)
    }
}

fn parse_size(text: &str) -> Result<(u32, u32)> {
    let size = text
        .split_once('x')
        .and_then(|(width, height)| Some((width.parse().ok()?, height.parse().ok()?)))
        .context("-size should look like 1024x768")?;
    let allowed = 64..=8192;
    ensure!(
        allowed.contains(&size.0) && allowed.contains(&size.1),
        "-size is out of range"
    );
    Ok(size)
}

fn parse_fps(text: &str) -> Result<u32> {
    let fps = text.parse().context("Bad frame rate")?;
    ensure!((1..=1000).contains(&fps), "Frame rate is out of range");
    Ok(fps)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> Result<Options> {
        Options::parse(line.split(' ').map(String::from))
    }

    #[test]
    fn takes_the_games_arguments() {
        let options = parse("-h localhost -p 9000 -a me -v -fps -rodat").unwrap();
        let account = Some("me".into());
        assert_eq!(
            options,
            Options {
                account,
                ..Options::default()
            }
        );
    }

    #[test]
    fn parses_its_own() {
        let options =
            parse("-size 1024x768 -fps 144 -idle-fps 5 -log-fps -background -inactive").unwrap();
        assert!(options.log_fps);
        assert!(options.background);
        assert!(options.inactive);
        assert_eq!(options.size, (1024, 768));
        assert_eq!((options.fps, options.idle_fps), (144, 5));
        for bad in ["-size 1024", "-size 0x0", "-fps 0", "-fps", "-idle-fps x"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
