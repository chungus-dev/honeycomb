use super::*;

#[test]
fn command_requires_an_absolute_drive_path() -> io::Result<()> {
    for invalid in [
        "client.exe",
        r"C:\folder\..\client.exe",
        r"C:\client.exe:stream",
        r"C:\nul.exe",
        r"\\?\UNC\server\share\client.exe",
        "C:\\bad\0name.exe",
        "C:\\bad\"name.exe",
    ] {
        assert!(
            matches!(
                Command::new(Path::new(invalid)),
                Err(e) if e.kind() == io::ErrorKind::InvalidInput),
            "Accepted {invalid:?}"
        );
    }

    for path in [
        r"C:\Program Files\client.exe",
        r"\\?\C:\client.exe",
        "C:/Тест сборки/客户端.exe",
    ] {
        let command = Command::new(Path::new(path))?;
        assert!(
            command
                .application
                .into_iter()
                .eq(path.encode_utf16().chain([0]))
        );
        let expected = format!("\"{path}\"\0");
        assert!(command.line.into_iter().eq(expected.encode_utf16()));
    }
    Ok(())
}

#[cfg(windows)]
#[test]
fn arguments_round_trip_through_windows() -> io::Result<()> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::UI::Shell::CommandLineToArgvW;

    let image = r"C:\Program Files\client.exe";
    let args = [
        "",
        "one two",
        "тест",
        r#"a\"b"#,
        r"C:\some path\",
        r#"foo""bar"#,
    ];
    let command = Command::new(Path::new(image))?.arguments(&args)?;
    let mut count = 0;
    // SAFETY: The input is NUL-terminated. Windows returns a single allocation
    // containing count pointers and their terminated UTF-16 strings.
    let parsed = unsafe {
        let pointers = CommandLineToArgvW(command.line.as_ptr(), &raw mut count);
        if pointers.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut parsed = Vec::new();
        for index in 0..count {
            let item = *pointers.offset(index as isize);
            let mut len = 0;
            while *item.add(len) != 0 {
                len += 1;
            }
            parsed.push(String::from_utf16_lossy(std::slice::from_raw_parts(
                item, len,
            )));
        }
        LocalFree(pointers.cast());
        parsed
    };
    assert!(
        parsed
            .iter()
            .map(String::as_str)
            .eq(std::iter::once(image).chain(args))
    );
    Ok(())
}

#[test]
fn command_limit_counts_quotes_escapes_and_utf16_terminator() -> io::Result<()> {
    let image = format!(r"C:\{}", "x".repeat(MAX_COMMAND_UNITS - 6));
    let full = Command::new(Path::new(&image))?;
    assert_eq!(full.line.len(), MAX_COMMAND_UNITS);
    assert!(full.arguments(&[""]).is_err());
    assert!(Command::new(Path::new(&format!("{image}x"))).is_err());

    for arg in ["bad\0arg", &"x".repeat(MAX_COMMAND_UNITS)] {
        assert!(
            Command::new(Path::new(r"C:\client.exe"))?
                .arguments(&[arg])
                .is_err()
        );
    }

    let shorter = &image[..image.len() - 5];
    for arg in ["🚀", r"\"] {
        let command = Command::new(Path::new(shorter))?.arguments(&[arg])?;
        assert_eq!(command.line.len(), MAX_COMMAND_UNITS);
        assert!(
            Command::new(Path::new(shorter))?
                .arguments(&[&format!("x{arg}")])
                .is_err()
        );
    }
    Ok(())
}

#[test]
fn wait_time_cannot_be_a_poll_or_an_infinite_wait() -> io::Result<()> {
    let infinite = u64::from(u32::MAX);
    for duration in [
        Duration::ZERO,
        Duration::from_micros(999),
        Duration::from_millis(infinite),
        Duration::from_millis(infinite + 1),
        Duration::MAX,
    ] {
        assert!(
            matches!(finite_timeout(duration), Err(e) if e.kind() == io::ErrorKind::InvalidInput)
        );
    }
    assert_eq!(finite_timeout(Duration::from_millis(1))?, 1);
    assert_eq!(
        finite_timeout(Duration::from_millis(infinite - 1))?,
        u32::MAX - 1
    );
    Ok(())
}

#[cfg(windows)]
#[test]
fn listener_substitution_preserves_argument_boundaries() -> io::Result<()> {
    use crate::LaunchArgument::{Endpoint, Literal};
    let address = "[::1]:45000".parse().map_err(io::Error::other)?;
    let image = Path::new(r"C:\client.exe");
    let args = [
        Literal("{endpoint}"),
        Endpoint {
            index: 0,
            prefix: "a \"b=",
            suffix: "\\",
        },
    ];
    let command = Command::new(image)?.network_arguments(&args, &[address])?;
    let expected = Command::new(image)?.arguments(&["{endpoint}", "a \"b=[::1]:45000\\"])?;
    assert_eq!(command.line, expected.line);
    assert!(Command::new(image)?.network_arguments(&args, &[]).is_err());
    Ok(())
}
