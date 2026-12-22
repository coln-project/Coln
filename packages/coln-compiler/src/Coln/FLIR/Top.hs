-- SPDX-FileCopyrightText: 2026 Coln contributors
--
-- SPDX-License-Identifier: Apache-2.0 OR MIT

module Coln.FLIR.Top where

import Coln.FLIR qualified as FLIR
import Coln.FLIR.Flatten
import Coln.SIR.Realm qualified as SIR

import Data.Map.Ordered qualified as OMap

sirToFLIR :: SIR.Realm -> FLIR.Module
sirToFLIR r = FLIR.Module $ OMap.assocs $ fmap flattenGenerator r.generators
