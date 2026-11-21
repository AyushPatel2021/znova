// What the build makes of a TypeScript file: types replaced by spaces, so positions do not move.

export function parse(batch                                  )       {
  const qty               = batch.cols.qty;
  if (qty.length > 0 && qty[0] < 0) throw new RangeError("bad quantity");
  return [];
}
