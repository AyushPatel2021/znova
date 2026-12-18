// DbConfig::new(u) in a comment
fn p() { Db::connect(&DbConfig::requests(u)); Control::connect_with(u, Limits::CONTROL); let s = "Admin::connect("; }
#[cfg(test)]
mod probe;
#[cfg(test)]
mod tests {
    fn t() { DbConfig::new(u); Admin::connect(u); }
}
