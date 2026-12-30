//! Test and measurement driver. Only this target links the command interpreter.
#![forbid(unsafe_code)]

mod offscreen;
mod script;
mod stand_ins;

include!("main.rs");

#[derive(Default)]
struct Controls {
    script: Option<Vec<(usize, script::Command)>>,
    runner: Option<script::Runner>,
    offscreen: bool,
    stand_ins: bool,
    recover: Option<PathBuf>,
}

impl Mode for Controls {
    fn help() -> String {
        format!("{}\n\nTest options:
  --script FILE       run commands and quit (no default profile or downloads)
  --offscreen         run without a window
  --stand-ins         use local test services and a new or test --profile DIR
                      with a public key, implies --local-only
  --recover PROGRAM   restart PROGRAM with the tabs after a crash",
            USAGE.replace("leanium-window", "leanium-driver"))
    }

    fn option(&mut self, arg: &str, mut value: impl FnMut() -> Result<String, String>) -> Result<(), String> {
        match arg {
            "--script" => {
                let file = value()?;
                let text = std::fs::read_to_string(&file).map_err(|e| format!("cannot read {file}: {e}"))?;
                self.script = Some(script::parse(&text).map_err(|e| format!("{file}: {e}"))?);
            }
            "--offscreen" => self.offscreen = true,
            "--stand-ins" => self.stand_ins = true,
            "--recover" => self.recover = Some(value()?.into()),
            _ => return Err(format!("unknown option {arg}")),
        }
        Ok(())
    }

    const SCRIPTED: bool = true;

    fn prepare(a: &mut Args, _: Option<PathBuf>) -> Result<Option<PathBuf>, String> {
        if a.controls.stand_ins && (a.controls.script.is_none() || a.profile.is_none()) {
            return Err("--stand-ins needs --script and --profile".into());
        }
        if a.controls.offscreen && a.controls.script.is_none() {
            return Err("--offscreen needs --script".into());
        }
        if a.controls.script.is_none() {
            return Err("leanium-driver needs --script".into());
        }
        if a.controls.offscreen && a.gpu {
            return Err("the GPU compositor needs a window".into());
        }
        lean_window::keep_inside();
        if a.controls.stand_ins {
            stand_ins::equip(&mut a.options);
        }
        Ok(a.controls.recover.take())
    }

    fn profile(&self, dir: &std::path::Path) -> Option<Result<Profile, String>> {
        self.stand_ins.then(|| stand_ins::open(dir, default_profile().as_deref()))
    }

    fn start(a: &mut Args) -> Option<Result<(), String>> {
        let commands = a.controls.script.take()?;
        if a.controls.offscreen {
            return Some(offscreen::run(std::mem::take(&mut a.options), a.size, a.scale.unwrap_or(1.0), commands));
        }
        a.controls.runner = Some(script::Runner::new(commands));
        None
    }

    fn tick(&mut self, o: &mut Open, scale: Option<f32>, now: &mut Instant, wake: &mut Option<Instant>) -> Result<bool, String> {
        use script::Step;
        let Some(r) = &mut self.runner else { return Ok(true) };
        loop {
            *now = Instant::now();
            match r.step(&mut o.browser, *now, o.period)? {
                Step::Done => return Ok(false),
                Step::Resize(w, h) => {
                    let s = scale.map_or(o.window.scale_factor(), f64::from);
                    let size = PhysicalSize::new((f64::from(w) * s) as u32, (f64::from(h) * s) as u32);
                    if let Some(size) = o.window.request_inner_size(size) {
                        o.browser.resize((size.width, size.height), scale_of(&o.window, scale), *now);
                    }
                }
                Step::Wait(at) => {
                    *wake = Some(at);
                    return Ok(true);
                }
            }
        }
    }
}

#[test]
fn the_driver_owns_the_test_options() {
    for flag in ["--script", "--offscreen", "--stand-ins", "--recover"] {
        assert!(Controls::help().contains(flag));
    }
    let file = std::env::temp_dir().join(format!("leanium-driver-{}.txt", std::process::id()));
    std::fs::write(&file, "quit").unwrap();
    let a = parse_args(&[
        "--offscreen".into(), "--stand-ins".into(), "--profile".into(), "test-profile".into(),
        "--recover".into(), "test-program".into(), "--script".into(), file.display().to_string(),
    ]).unwrap();
    std::fs::remove_file(file).unwrap();
    assert!(a.controls.offscreen && a.controls.stand_ins && a.options.local_only);
    assert_eq!(a.options.recovery.unwrap().window, PathBuf::from("test-program"));
    assert_eq!(a.controls.script.unwrap(), [(1, script::Command::Quit)]);
}
