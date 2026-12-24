// Prices and totals.
export function formatPrice(amount: number): string {
  return "$" + amount.toFixed(2);
}

export const TAX_RATE = 0.2;
