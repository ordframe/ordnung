import { weeklyPayCents } from "./overtimePolicy.js";
import { prorateSalaryCents } from "./salaryProration.js";

/**
 * Builds one pay run from hourly and salaried employee records. Each record
 * contributes one pay line and the run total is the sum of all pay lines.
 */
export function runPayroll({ hourly = [], salaried = [] } = {}) {
  const lines = [];
  let totalCents = 0;
  for (const employee of hourly) {
    const payCents = weeklyPayCents(employee.minutes, employee.hourlyRateCents);
    lines.push({ employeeId: employee.employeeId, kind: "hourly", payCents });
    totalCents += payCents;
  }
  for (const employee of salaried) {
    const payCents = prorateSalaryCents(
      employee.monthlyBaseCents,
      employee.scheduledDays,
      employee.attendedDays,
    );
    lines.push({ employeeId: employee.employeeId, kind: "salaried", payCents });
    totalCents += payCents;
  }
  return { totalCents, lines };
}
