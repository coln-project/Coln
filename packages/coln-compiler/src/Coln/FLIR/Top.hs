-- SPDX-FileCopyrightText: 2026 Coln contributors
--
-- SPDX-License-Identifier: Apache-2.0 OR MIT

module Coln.FLIR.Top where

import Coln.FLIR.Flatten
import Coln.FLIR qualified as FLIR
import Coln.SIR.Realm qualified as SIR

import Data.Map.Ordered qualified as OMap

sirToFLIR :: SIR.Realm -> FLIR.Schema
sirToFLIR r = FLIR.Schema $ OMap.assocs $ fmap flattenGenerator r.generators
