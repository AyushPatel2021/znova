fn o() { cfg.connect(NoTls); tokio_postgres::connect(u, NoTls); }
pub(crate) fn open_owned() {}
