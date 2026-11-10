-- SPDX-FileCopyrightText: 2026 Coln contributors
--
-- SPDX-License-Identifier: Apache-2.0 OR MIT

module Coln.Util.Report where

import Control.Exception (Exception, throwIO)
import Control.Monad.IO.Class (MonadIO, liftIO)
import Data.Functor.Contravariant (Contravariant (contramap))
import Diagnostician

data DiagnosticEnv c = DiagnosticEnv
  { reporter :: Reporter c
  , file :: File
  }

instance Contravariant DiagnosticEnv where
  contramap f d = d{reporter = contramap f d.reporter}

reportNote :: (MonadIO m) => DiagnosticEnv c -> Span -> c -> DDoc -> Maybe DDoc -> m ()
reportNote dc s c m n = liftIO do
  let n' = Note (Just $ SourceLoc dc.file s) n
  let d = Diagnostic c m [n']
  reportTo dc.reporter d

report :: (MonadIO m) => DiagnosticEnv c -> Span -> c -> DDoc -> m ()
report dc s c m = reportNote dc s c m Nothing

data FailException = GiveUp
  deriving (Show)

instance Exception FailException

failWithNote :: (MonadIO m) => DiagnosticEnv c -> Span -> c -> DDoc -> Maybe DDoc -> m a
failWithNote e s c m n = do
  reportNote e s c m n
  liftIO $ throwIO GiveUp

failWith :: (MonadIO m) => DiagnosticEnv c -> Span -> c -> DDoc -> m a
failWith e s c m = failWithNote e s c m Nothing
