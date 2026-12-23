                                                  

/** The schedule `tick` (schedules.ts): changes nothing; it exists so the job tables hold rows. */
export function tick(_batch       )           {
  return { ops: [] };
}
