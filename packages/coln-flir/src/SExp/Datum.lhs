\ignore{
\begin{code}
module SExp.Datum where

import Data.ByteString (ByteString)
import Data.Text (Text)
import Data.Vector qualified as V
\end{code}
}

The concept of an ``s-expression'' has been around since the first LISP interpreter. We follow the conventions of the R7RS standard, which define s-expressions as a format in which \emph{data} may be written. In other words, an s-expression is the textual representation of a \emph{datum}. S-expressions may be used to encode many different types of data, and the data that we are interested in encoding in FLIR is different from the data encoded in a scheme program. We follow the convention from R7RS that datums are either \emph{simple datums} (integers, strings, various kinds of identifiers, etc.) or \emph{compound datums} (lists of datums).
  
We include a type parameter |l| in the definition of |Datum| so that when parsing, we can store source locations, but when creating s-expressions from code, we do not have to have source locations (in that case, we use |SExp ()|).

\begin{code}
data Datum l
  =  DSimple SimpleDatum l
  |  DCompound (Data l) l
  deriving (Eq, Show, Functor)

type Data l = [Datum l]

newtype Symbol = Symbol { content :: Text }
  deriving (Eq, Ord, Show)

data SimpleDatum
  =  DInt Int
  |  DString Text
  |  DVar Text
  |  DSymbol Symbol
  |  DKeyword Text
  |  DHash ByteString
  deriving (Eq, Show)
\end{code}

We implement the conversion from the algebraic data structures that make up FLIR to data using the typeclasses |Serialize| and |SerializeMany|.

\begin{code}
class Serialize a where
  ser :: a -> Datum ()

class SerializeMany a where
  serMany :: a -> Data ()
\end{code}

\noindent |Serialize| is implemented for some basic classes as follows.

\begin{code}
compound_ :: [Datum ()] -> Datum ()
compound_ xs = DCompound xs ()

instance Serialize (Datum ()) where
  ser = id

instance Serialize a => Serialize [a] where
  ser xs = compound_ (fmap ser xs)

instance (Serialize a, Serialize b) => Serialize (a, b) where
  ser (x, y) = ser [ser x, ser y]
  
instance (Serialize a, Serialize b, Serialize c) => Serialize (a, b, c) where
  ser (x, y, z) = ser [ser x, ser y, ser z]

instance Serialize SimpleDatum where
  ser a = DSimple a ()

instance Serialize Int where
  ser i = ser $ DInt i

instance Serialize Symbol where
  ser s = ser $ DSymbol s

instance Serialize ByteString where
  ser s = ser $ DHash s

kw :: Text -> Datum ()
kw t = ser $ DKeyword t
\end{code}

\noindent This allows us to produce @(plus 1 2)@ with |ser (kw "plus", 1, 2)|.

In FLIR data structures, variables are often identified by integers, which count from the start of the context. We include a special class to serialize these with variable names substituted in for numerical index.

\begin{code}
newtype Env = Env { names :: V.Vector Text }

newtype Id = Id { index :: Int }
  deriving (Eq, Ord, Show)

class SerializeInEnv a where
  serIn :: Env -> a -> Datum ()

instance SerializeInEnv Id where
  serIn e i = ser $ DVar $ e.names V.! i.index
\end{code}
