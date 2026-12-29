#!/bin/sh
# Pixel 3 (SDM845) CPU/GPU scheduler & IRQ affinity tuning
set -u

# Silver little cores (policy0): keep responsive (1ms) for display/system IRQ wakeups
if [ -d /sys/devices/system/cpu/cpufreq/policy0 ]; then
  echo schedutil > /sys/devices/system/cpu/cpufreq/policy0/scaling_governor 2>/dev/null || true
  echo 1000 > /sys/devices/system/cpu/cpufreq/policy0/schedutil/rate_limit_us 2>/dev/null || true
fi

# Gold big cores (policy4): aggressive ramp-up as soon as load hits big cores (0.5ms)
if [ -d /sys/devices/system/cpu/cpufreq/policy4 ]; then
  echo schedutil > /sys/devices/system/cpu/cpufreq/policy4/scaling_governor 2>/dev/null || true
  echo 500 > /sys/devices/system/cpu/cpufreq/policy4/schedutil/rate_limit_us 2>/dev/null || true
fi

# Adreno 630 GPU: 16ms polling (1 frame @ 60Hz) + allow 'render' group (deniald) to raise min_freq floor
if [ -d /sys/class/devfreq/5000000.gpu ]; then
  echo 16 > /sys/class/devfreq/5000000.gpu/polling_interval 2>/dev/null || true
  chgrp render /sys/class/devfreq/5000000.gpu/min_freq 2>/dev/null || true
  chmod 0664 /sys/class/devfreq/5000000.gpu/min_freq 2>/dev/null || true
fi

# Move GPU & touchscreen IRQs off Silver CPU0 onto Gold cores (CPU 4/5) where deniald/Flutter run
pin_irq() {
  name="$1"
  cpu="$2"
  irq="$(awk -v n="$name" '$NF == n {gsub(":", "", $1); print $1; exit}' /proc/interrupts)"
  if [ -n "$irq" ] && [ -w "/proc/irq/$irq/smp_affinity_list" ]; then
    echo "$cpu" > "/proc/irq/$irq/smp_affinity_list" 2>/dev/null || true
  fi
}

pin_irq "gpu-irq" 4
pin_irq "stmfts_irq" 5
pin_irq "888000.i2c" 5
pin_irq "dpu_irq" 6
pin_irq "mdss" 6

exit 0
