<?php

declare(strict_types=1);

namespace App;

final class Alarm
{
    public function __construct(private Siren $siren)
    {
    }

    public function check(int $degrees): bool
    {
        if ($degrees > 60) {
            $this->siren->sound(3);

            return true;
        }

        return false;
    }
}
