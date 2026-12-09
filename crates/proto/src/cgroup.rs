/// Checks the kernel's unit-membership record: whether a line of `cgroup`
/// (the text of `/proc/<pid>/cgroup`) names `unit` as a whole slash-separated
/// path segment. `ProtectControlGroups=` makes that record read-only to the
/// resident so it cannot assume another unit's identity.
pub fn cgroup_names_unit(cgroup: &str, unit: &str) -> bool {
    cgroup.lines().any(|line| {
        let path = line.rsplit_once(':').map_or(line, |(_, path)| path);
        path.split('/').any(|segment| segment == unit)
    })
}
