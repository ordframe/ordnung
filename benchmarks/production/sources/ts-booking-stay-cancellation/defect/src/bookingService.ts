import { staysOverlap, nights, type Stay } from "./stayCalendar.ts";
import { cancellationFeeCents, type Booking } from "./cancellationPolicy.ts";

export interface RoomBooking extends Booking {
  readonly totalCents: number;
}

/**
 * Room inventory and cancellation quotes.
 *
 * reserve() rejects an overlapping stay with ROOM_UNAVAILABLE and leaves the
 * inventory unchanged. It returns totalCents for all nights. cancellationFee()
 * applies the cancellation policy to a booking.
 */
export class BookingService {
  private readonly stays: Stay[];

  constructor(existingStays: readonly Stay[] = []) {
    this.stays = existingStays.map((stay) => ({ ...stay }));
  }

  quote(stay: Stay, nightlyRateCents: number): number {
    if (!Number.isInteger(nightlyRateCents) || nightlyRateCents <= 0) {
      throw new RangeError("nightlyRateCents must be a positive integer");
    }
    return nightlyRateCents * nights(stay);
  }

  reserve(request: Stay, nightlyRateCents: number): RoomBooking {
    const totalCents = this.quote(request, nightlyRateCents);
    if (this.stays.some((stay) => staysOverlap(stay, request))) {
      throw new Error("ROOM_UNAVAILABLE");
    }
    const booking: RoomBooking = {
      stay: { ...request },
      nightlyRateCents,
      totalCents,
    };
    this.stays.push(booking.stay);
    return booking;
  }

  cancellationFee(booking: Booking, requestedAtMs: number): number {
    return cancellationFeeCents(booking, requestedAtMs);
  }
}
