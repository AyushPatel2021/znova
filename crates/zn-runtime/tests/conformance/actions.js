// An action returns a write set; the host applies it in a savepoint.
export function mark_checked(batch, params) {
  const { id } = batch.cols;
  const ops = [];
  for (let i = 0; i < batch.length; i++) {
    ops.push({ op: "update", model: "sales:order", id: Number(id[i]), values: { checked_at: params.now } });
  }
  return { ops, messages: [`${batch.length} orders checked`] };
}

export function try_read() {
  return host.read("sales:order", [1], ["note"]);
}

export function bad_op() {
  return { ops: [{ op: "upsert", model: "sales:order" }] };
}
