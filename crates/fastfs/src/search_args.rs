/// Preserve Unix option case while retaining the existing descriptive aliases.
pub(crate) fn normalize(args: &[String]) -> Vec<String> {
    let mut result = Vec::new();
    let mut ended = false;
    let mut value_next = false;
    for arg in args {
        if ended || value_next {
            result.push(arg.clone());
            value_next = false;
            continue;
        }
        if arg == "--" {
            ended = true;
            result.push(arg.clone());
            continue;
        }
        let alias = match arg.as_str() {
            "-AfterContext" => "-A",
            "-BeforeContext" => "-B",
            "-Context" => "-C",
            "-Count" => "-c",
            "-FilesWithMatches" => "-l",
            "-Hidden" => "--hidden",
            "-NoIgnore" => "--no-ignore",
            "-Follow" => "-L",
            "-Text" | "-All" => "-a",
            "-IgnoreCase" => "-i",
            "-SmartCase" => "-S",
            "-FixedStrings" => "-F",
            "-WordRegexp" => "-w",
            "-LineRegexp" => "-x",
            "-Pattern" => "-e",
            "-MaxCount" => "-m",
            "-Glob" => "-g",
            _ => arg,
        };
        if alias.starts_with("--")
            && let Some((name, value)) = alias.split_once('=')
        {
            result.extend([name.to_owned(), value.to_owned()]);
            continue;
        }
        if alias.starts_with('-') && !alias.starts_with("--") && alias.len() > 2 {
            let cluster = &alias[1..];
            let mut expanded = Vec::new();
            let mut valid = true;
            for (index, flag) in cluster.char_indices() {
                if flag.is_ascii() && b"niSFwxavcolqUPz".contains(&(flag as u8)) {
                    expanded.push(format!("-{flag}"));
                } else if flag.is_ascii() && b"ABCmefgtTEr".contains(&(flag as u8)) {
                    expanded.push(format!("-{flag}"));
                    let attached = &cluster[index + 1..];
                    if attached.is_empty() {
                        value_next = true;
                    } else {
                        expanded.push(attached.to_owned());
                    }
                    break;
                } else {
                    valid = false;
                    break;
                }
            }
            if valid {
                result.extend(expanded);
                continue;
            }
        }
        value_next = matches!(
            alias,
            "-A" | "-B"
                | "-C"
                | "-m"
                | "-e"
                | "-f"
                | "-g"
                | "-t"
                | "-T"
                | "-E"
                | "-r"
                | "--after-context"
                | "--before-context"
                | "--context"
                | "--max-count"
                | "--regexp"
                | "--file"
                | "--glob"
                | "--type"
                | "--type-not"
                | "--type-add"
                | "--encoding"
                | "--replace"
        );
        result.push(alias.to_owned());
    }
    result
}

pub(crate) fn extended(args: &[String]) -> bool {
    let mut ended = false;
    let mut value_next = false;
    let mut patterns = 0;
    for arg in args {
        if ended || value_next {
            value_next = false;
            continue;
        }
        if arg == "--" {
            ended = true;
            continue;
        }
        if matches!(
            arg.as_str(),
            "-v" | "--invert-match"
                | "-o"
                | "--only-matching"
                | "-f"
                | "--file"
                | "-U"
                | "--multiline"
                | "--multiline-dotall"
                | "-P"
                | "--pcre2"
                | "--json"
                | "-r"
                | "--replace"
                | "--files"
                | "-t"
                | "--type"
                | "-T"
                | "--type-not"
                | "--type-add"
                | "--type-list"
                | "--count-matches"
                | "--files-without-match"
                | "-q"
                | "--quiet"
                | "-E"
                | "--encoding"
        ) || arg == "-"
        {
            return true;
        }
        if matches!(arg.as_str(), "-e" | "--regexp") {
            patterns += 1;
            if patterns > 1 {
                return true;
            }
        }
        value_next = matches!(
            arg.as_str(),
            "-A" | "-B"
                | "-C"
                | "-m"
                | "-e"
                | "-g"
                | "--after-context"
                | "--before-context"
                | "--context"
                | "--max-count"
                | "--regexp"
                | "--glob"
        );
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_case_expands_clusters_and_preserves_values() {
        let result = normalize(
            &[
                "-A1", "-c", "-C", "2", "-or", "$1", "-e", "-Count", "--", "-or",
            ]
            .map(str::to_owned),
        );
        assert_eq!(
            result,
            [
                "-A", "1", "-c", "-C", "2", "-o", "-r", "$1", "-e", "-Count", "--", "-or"
            ]
        );
    }
    #[test]
    fn values_are_not_mistaken_for_optional_modes() {
        assert!(!extended(&normalize(
            &["-e", "-o", "file"].map(str::to_owned)
        )));
        assert!(extended(&normalize(
            &["-e", "a", "-e", "b"].map(str::to_owned)
        )));
        assert!(extended(&normalize(
            &["-e", "pattern", "-"].map(str::to_owned)
        )));
    }
}
